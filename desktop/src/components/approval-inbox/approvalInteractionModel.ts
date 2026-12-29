// Typed state for T3 requests (`t3r-*`) and native secret prompts (`sec_*`).
// Native approvals (`apr-*`) stay in `approvalInboxModel.ts`. The two are never converted into each other.
import type {
  ApprovalAnswer, ApprovalCard, ApprovalChoice, ApprovalQuestion, ApprovalReceipt, ApprovalSecretMetadata,
} from "../../generated/v1-approvals";
import { OwnerApiError } from "../../humanApprovals";

export type Interaction =
  | { source: "t3"; id: string; card: ApprovalCard }
  | { source: "orbis"; id: string; secret: ApprovalSecretMetadata };

export const t3Interaction = (card: ApprovalCard): Interaction => ({ source: "t3", id: card.id, card });
export const secretInteraction = (secret: ApprovalSecretMetadata): Interaction =>
  ({ source: "orbis", id: secret.request_id, secret });

/** What was sent. A later check must repeat it exactly. */
export interface Attempt {
  revision: string;
  action_sha256: string;
  attemptId: string;
}

export type InteractionPhase = "ready" | "sending" | "checking" | "unconfirmed" | "recorded" | "stale";

export interface InteractionState {
  phase: InteractionPhase;
  attempt?: Attempt;
  /** Code of the last problem. `noticeFor` turns it into text. */
  notice?: string;
}

export const READY: InteractionState = { phase: "ready" };
export const isBusy = (state: InteractionState) => state.phase === "sending" || state.phase === "checking";

export const CHOICE_LABELS: Record<ApprovalChoice, string> = {
  accept: "Approve once",
  decline: "Decline",
  cancel: "Cancel request",
};

export const SIGN_IN_CODES: ReadonlySet<string> = new Set(["unauthorized", "owner_session_required", "owner_session_ended"]);
const STALE_CODES: ReadonlySet<string> = new Set([
  "stale_request", "review_in_t3", "t3_thread_transferred", "approval_not_found",
  "secret_request_not_found", "secret_request_not_pending",
]);

const SIGN_IN = "Owner sign-in required. Sign in with your browser session.";
const CHANGED = "Request changed or moved. Review the updated card before replying.";
const NOTICES: Record<string, string> = {
  unauthorized: SIGN_IN,
  owner_session_required: SIGN_IN,
  owner_session_ended: SIGN_IN,
  owner_enrollment_required: "Confirm ownership on this computer to answer T3 requests.",
  untrusted_connection: "Direct loopback or HTTPS connection required for owner actions.",
  origin_mismatch: "Direct loopback or HTTPS connection required for owner actions.",
  t3_refused: "T3 refused this reply. Review the request in T3.",
  approval_not_found: "Request no longer open.",
  secret_request_not_found: "Request no longer open.",
  secret_request_not_pending: "Request no longer open.",
  stale_request: CHANGED,
  review_in_t3: CHANGED,
  t3_thread_transferred: CHANGED,
  attempt_conflict: "Another reply attempt is already recorded for this request.",
  reply_busy: "Another reply is in flight. Wait, then try again.",
  replies_stopped: "Replies paused by Emergency Stop. Clear ESTOP to resume.",
  t3_rpc_unavailable: "T3 reply channel unavailable. Complete in T3 or retry when T3 reconnects.",
  t3_unavailable: "T3 unavailable.",
  t3_unsupported: "This T3 version does not support replies from Orbis. Complete requests in T3.",
  t3_writer_elsewhere: "Another Orbis instance owns T3 writes.",
  state_unavailable: "Orbis cannot read its reply records.",
  auth_unavailable: "Orbis cannot read its sign-in records.",
  auth_disabled: "Login is off. Turn it on in Settings → Enable Login.",
  invalid_login: "Wrong username or password.",
  locked: "Too many sign-in attempts. Wait, then try again.",
  invalid_reply: "T3 cannot accept this answer. Review the request in T3.",
  payload_too_large: "The reply is too long.",
  invalid_input: "The reply is not valid. Nothing was sent.",
  empty_secret: "Enter a value.",
  secret_request_denied: "The daemon refused this secret request.",
  secret_file_write_failed: "The daemon could not save the secret.",
  daemon_offline: "The Orbis daemon is not running. Nothing was sent.",
  daemon_shutting_down: "The Orbis daemon is shutting down.",
  main_window_only: "Open the main window to answer.",
  unconfirmed: "The reply is not confirmed. Check status. Orbis will not send it again.",
  no_record: "Orbis has no record of this reply. Review the request in T3.",
  secret_unconfirmed: "The result is unknown. Refresh to see whether the request is still open.",
  secret_still_open: "The request is still open.",
};
export const noticeFor = (code: string): string => NOTICES[code] ?? "The request failed.";

export function toOwnerError(error: unknown): OwnerApiError {
  return error instanceof OwnerApiError ? error : new OwnerApiError("no_reply", null, true);
}

/** True when the request may have been carried out and nothing says how it ended. */
function outcomeUnknown(error: OwnerApiError): boolean {
  if (!error.sent) return false;
  return error.status === null || (error.status >= 500 && NOTICES[error.code] === undefined);
}

export function afterReceipt(receipt: ApprovalReceipt, attempt: Attempt): InteractionState {
  switch (receipt.status) {
    case "recorded": return { phase: "recorded", attempt };
    case "resolved_elsewhere": return { phase: "stale", attempt, notice: "approval_not_found" };
    case "unknown": return { phase: "unconfirmed", attempt, notice: "no_record" };
    default: return { phase: "unconfirmed", attempt, notice: "unconfirmed" };
  }
}

/** A refusal the daemon names means nothing was sent to T3. Everything else is unconfirmed. */
export function afterRespondError(error: OwnerApiError, attempt: Attempt): InteractionState {
  if (outcomeUnknown(error)) return { phase: "unconfirmed", attempt, notice: "unconfirmed" };
  if (STALE_CODES.has(error.code)) return { phase: "stale", attempt, notice: error.code };
  // Another attempt holds this request and this one was never recorded, so there is nothing to check.
  // The card stays locked until the next list says what state the request is in.
  if (error.code === "attempt_conflict") return { phase: "stale", notice: error.code };
  return { phase: "ready", notice: error.code };
}

/** A failed check proves nothing about the reply, so the card stays locked. */
export function afterCheckError(error: OwnerApiError, attempt: Attempt): InteractionState {
  if (STALE_CODES.has(error.code)) return { phase: "stale", attempt, notice: error.code };
  return { phase: "unconfirmed", attempt, notice: NOTICES[error.code] ? error.code : "unconfirmed" };
}

export function afterSecretError(error: OwnerApiError): InteractionState {
  if (outcomeUnknown(error)) return { phase: "unconfirmed", notice: "secret_unconfirmed" };
  if (STALE_CODES.has(error.code)) return { phase: "stale", notice: error.code };
  return { phase: "ready", notice: error.code };
}

/** A card with a new revision or action is a different request. Its old state no longer applies. */
export function stateFor(state: InteractionState | undefined, card: ApprovalCard): InteractionState {
  if (!state) return READY;
  if (isBusy(state) || !state.attempt) return state;
  const same = state.attempt.revision === card.revision && state.attempt.action_sha256 === card.action_sha256;
  return same ? state : READY;
}

export interface AnswerDraft {
  options: readonly string[];
  text: string;
}
export type QuestionDraft = Readonly<Record<string, AnswerDraft>>;
export const EMPTY_ANSWER: AnswerDraft = { options: [], text: "" };
export const MAX_ANSWER_CHARS = 2000;

/** Choosing an option clears the typed answer, because a question takes one answer. */
export function toggleOption(question: ApprovalQuestion, answer: AnswerDraft, option: string): AnswerDraft {
  if (question.mode !== "multiple") return { options: [option], text: "" };
  const options = answer.options.includes(option)
    ? answer.options.filter(id => id !== option)
    : [...answer.options, option];
  return { options, text: "" };
}

export type DraftResult = { ok: true; answers: ApprovalAnswer[] } | { ok: false; problem: string };

export function buildAnswers(questions: readonly ApprovalQuestion[], draft: QuestionDraft): DraftResult {
  const answers: ApprovalAnswer[] = [];
  for (const question of questions) {
    const { options, text } = draft[question.id] ?? EMPTY_ANSWER;
    const fail = (problem: string): DraftResult => ({ ok: false, problem: `${problem}: ${question.text}` });
    const known = options.every(id => question.options.some(option => option.id === id));
    if (!known || new Set(options).size !== options.length) return fail("Choose again");
    if (text.trim() !== "") {
      if (!question.allow_text && question.mode !== "text") return fail("Choose an option");
      if ([...text].length > MAX_ANSWER_CHARS) return fail(`Use at most ${MAX_ANSWER_CHARS} characters`);
      answers.push({ kind: "text", question_id: question.id, text });
    } else if (options.length > 0 && question.mode === "multiple") {
      answers.push({ kind: "multiple", question_id: question.id, option_ids: [...options] });
    } else if (options.length === 1 && question.mode === "single") {
      answers.push({ kind: "single", question_id: question.id, option_id: options[0] });
    } else if (question.required || options.length > 0) {
      return fail("Answer required");
    }
  }
  return answers.length > 0 ? { ok: true, answers } : { ok: false, problem: "Answer at least one question." };
}
