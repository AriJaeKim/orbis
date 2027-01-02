// Owner-session client for T3 requests and native secret prompts.
//
// These routes reject bearer credentials. The desktop app uses the native cookie jar in `human_ipc.rs`.
// The browser-hosted app uses the same-origin session cookie. Neither path retries, and a lost reply is
// reported as sent, so the caller checks the attempt and never sends it again.
import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "./api";
import { isBrowserHostedOrigin } from "./browserDaemonTransport";
import { isObj, type Obj } from "./daemonValues";
import type {
  ApprovalBody, ApprovalCard, ApprovalCheckInput, ApprovalOption, ApprovalQuestion, ApprovalReceipt,
  ApprovalRespondInput, ApprovalSecretMetadata, ApprovalSecretReceipt, ApprovalSection,
} from "./generated/v1-approvals";
import { V1_ROUTES } from "./generated/v1-client";

export const OWNER_TIMEOUT_MS = 25_000;
const MAX_REPLY_CHARS = 2 * 1024 * 1024;
const SCHEMA_VERSION = 1;
const T3_REQUEST_ID = /^t3r-[0-9a-f]{48}$/;
const SECRET_REQUEST_ID = /^sec_[0-9a-f]{32}$/;
const SHA256 = /^[0-9a-f]{64}$/;
const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const SAFE_CODE = /^[a-z0-9_]{1,64}$/;

/** `sent` is false only when the request certainly never left this app. */
export class OwnerApiError extends Error {
  constructor(readonly code: string, readonly status: number | null, readonly sent: boolean) {
    super(`Owner request failed: ${code}`);
    this.name = "OwnerApiError";
  }
}

export interface OwnerApi {
  signIn(username: string, password: string): Promise<void>;
  signOut(): Promise<void>;
  /** `null`: this session is not the signed-in owner's. */
  t3Requests(): Promise<ApprovalSection | null>;
  respond(id: string, input: ApprovalRespondInput): Promise<ApprovalReceipt>;
  /** Looks up an earlier attempt. It never sends the reply. */
  check(id: string, input: ApprovalCheckInput): Promise<ApprovalReceipt>;
  secrets(): Promise<ApprovalSecretMetadata[]>;
  submitSecret(id: string, value: string): Promise<ApprovalSecretReceipt>;
  cancelSecret(id: string): Promise<ApprovalSecretReceipt>;
}

export const isT3RequestId = (id: unknown): id is string => typeof id === "string" && T3_REQUEST_ID.test(id);
export const isSecretRequestId = (id: unknown): id is string => typeof id === "string" && SECRET_REQUEST_ID.test(id);

const badReply = () => new OwnerApiError("bad_reply", null, true);
const invalidInput = () => new OwnerApiError("invalid_input", null, false);

function errorCode(value: unknown): string {
  return typeof value === "string" && SAFE_CODE.test(value) ? value : "refused";
}

async function native(call: () => Promise<unknown>): Promise<unknown> {
  try {
    return await call();
  } catch (raw) {
    if (!isObj(raw) || typeof raw.code !== "string") throw new OwnerApiError("no_reply", null, true);
    throw new OwnerApiError(errorCode(raw.code), typeof raw.status === "number" ? raw.status : null, raw.sent !== false);
  }
}

async function hosted(method: "GET" | "POST", path: string, body?: object): Promise<unknown> {
  if (!isBrowserHostedOrigin()) throw new OwnerApiError("daemon_offline", null, false);
  const init: RequestInit = {
    method,
    credentials: "same-origin",
    cache: "no-store",
    redirect: "error",
    signal: AbortSignal.timeout(OWNER_TIMEOUT_MS),
    headers: body ? { Accept: "application/json", "Content-Type": "application/json" } : { Accept: "application/json" },
    ...(body ? { body: JSON.stringify(body) } : {}),
  };
  let status: number;
  let text: string;
  try {
    const reply = await fetch(path, init);
    status = reply.status;
    text = await reply.text();
  } catch {
    // A rejected fetch cannot prove that the daemon did not receive the request.
    throw new OwnerApiError("no_reply", null, true);
  }
  let value: unknown = null;
  try {
    if (text.length <= MAX_REPLY_CHARS) value = JSON.parse(text);
  } catch { /* Handled below as an unreadable reply. */ }
  if (status === 200 || status === 202) {
    if (!isObj(value)) throw badReply();
    return value;
  }
  throw new OwnerApiError(errorCode(isObj(value) && isObj(value.error) ? value.error.code : null), status, true);
}

function envelope(raw: unknown): Obj {
  if (!isObj(raw) || raw.schema_version !== SCHEMA_VERSION || raw.ok !== true) throw badReply();
  return raw;
}

const str = (v: unknown): v is string => typeof v === "string";
const strings = (row: Obj, keys: string[]) => keys.every(key => str(row[key]));
const optional = (v: unknown) => v === undefined || v === null || str(v);
const oneOf = (v: unknown, values: readonly string[]) => str(v) && values.includes(v);
const unique = (values: unknown[]) => new Set(values).size === values.length;

function isOption(raw: unknown): raw is ApprovalOption {
  return isObj(raw) && strings(raw, ["id", "label", "description"]);
}

function isQuestion(raw: unknown): raw is ApprovalQuestion {
  return isObj(raw) && strings(raw, ["id", "text"]) && oneOf(raw.mode, ["single", "multiple", "text"]) &&
    typeof raw.allow_text === "boolean" && typeof raw.required === "boolean" &&
    Array.isArray(raw.options) && raw.options.every(isOption) && unique(raw.options.map(option => option.id));
}

function isBody(raw: unknown): raw is ApprovalBody {
  if (!isObj(raw)) return false;
  if (raw.kind === "approval") {
    return strings(raw, ["title", "action", "target", "scope", "effect"]) && Array.isArray(raw.allowed) &&
      raw.allowed.every(choice => oneOf(choice, ["accept", "decline", "cancel"])) && unique(raw.allowed);
  }
  if (raw.kind === "question") {
    return Array.isArray(raw.questions) && raw.questions.length > 0 && raw.questions.every(isQuestion) &&
      unique(raw.questions.map(question => question.id));
  }
  return raw.kind === "secret" && strings(raw, ["label", "hint"]) && raw.delivery === "t3_only";
}

/** Exact card or nothing. An ID is never shortened and a kind is never guessed. */
export function isApprovalCard(raw: unknown): raw is ApprovalCard {
  return isObj(raw) && isT3RequestId(raw.id) &&
    str(raw.revision) && SHA256.test(raw.revision) && str(raw.action_sha256) && SHA256.test(raw.action_sha256) &&
    strings(raw, ["thread_id", "run_id", "project_id", "requested_by", "requested_at"]) && optional(raw.expires_at) &&
    oneOf(raw.state, ["pending", "sending", "recorded", "unconfirmed", "unavailable"]) && isBody(raw.body);
}

/** Unreadable and repeated cards are dropped and count as truncated, so the list is never shown as complete. */
export function parseT3Section(raw: unknown): ApprovalSection | null {
  const { t3 } = envelope(raw);
  if (t3 === undefined || t3 === null) return null;
  if (!isObj(t3) || !Array.isArray(t3.items) || typeof t3.truncated !== "boolean" ||
      !oneOf(t3.status, ["ok", "offline", "unsupported", "unavailable", "needs_enrollment"])) throw badReply();
  const seen = new Set<string>();
  const items = t3.items.filter(isApprovalCard).filter(({ id }) => !seen.has(id) && seen.add(id));
  const complete = items.length === t3.items.length;
  return { status: t3.status as ApprovalSection["status"], truncated: t3.truncated || !complete, items };
}

function parseSecrets(raw: unknown): ApprovalSecretMetadata[] {
  const { pending } = envelope(raw);
  const valid = (row: unknown): row is ApprovalSecretMetadata => isObj(row) && isSecretRequestId(row.request_id) &&
    strings(row, ["label", "hint", "created_at", "expires_at"]) && oneOf(row.delivery, ["file", "token"]) &&
    optional(row.thread_id) && optional(row.run_id);
  if (!Array.isArray(pending) || !pending.every(valid) || !unique(pending.map(row => row.request_id))) throw badReply();
  return pending;
}

const OUTCOMES = ["recorded", "sending", "unconfirmed", "resolved_elsewhere", "unknown"];

/** The receipt must name the exact request and attempt that was sent. */
function receipt(raw: unknown, id: string, sent: ApprovalCheckInput): ApprovalReceipt {
  if (!isObj(raw) || raw.schema_version !== SCHEMA_VERSION || raw.id !== id || raw.revision !== sent.revision ||
      raw.action_sha256 !== sent.action_sha256 || raw.attemptId !== sent.attemptId || !oneOf(raw.status, OUTCOMES)) {
    throw badReply();
  }
  return raw as ApprovalReceipt;
}

function secretReceipt(raw: unknown, id: string, status: string): ApprovalSecretReceipt {
  const row = envelope(raw);
  if (row.request_id !== id || row.status !== status) throw badReply();
  return row as ApprovalSecretReceipt;
}

const route = (path: string, id: string) => path.replace("{id}", id);

function requirePin(id: string, input: ApprovalCheckInput) {
  if (!isT3RequestId(id) || !SHA256.test(input.revision) || !SHA256.test(input.action_sha256) ||
      !UUID_V4.test(input.attemptId)) throw invalidInput();
}

function requireSecret(id: string) {
  if (!isSecretRequestId(id)) throw invalidInput();
}

const send = (call: () => Promise<unknown>, path: string, body: object) =>
  isLiveTauri() ? native(call) : hosted("POST", path, body);

const logoutListeners = new Set<() => void>();

export function subscribeOwnerLogout(listener: () => void): () => void {
  logoutListeners.add(listener);
  return () => {
    logoutListeners.delete(listener);
  };
}

function notifyOwnerLogout(): void {
  for (const listener of [...logoutListeners]) {
    listener();
  }
}

export const ownerApi: OwnerApi = {
  async signIn(username, password) {
    const raw = await send(() => invoke("owner_login", { username, password }), V1_ROUTES.postAuthLogin,
      { username, password, stay_logged_in: false });
    if (!isObj(raw) || raw.authenticated !== true) throw badReply();
  },
  async signOut() {
    try {
      await send(() => invoke("owner_logout", {}), V1_ROUTES.postAuthLogout, {});
    } finally {
      notifyOwnerLogout();
    }
  },
  async t3Requests() {
    return parseT3Section(isLiveTauri() ? await native(() => invoke("owner_list_approvals")) : await hosted("GET", V1_ROUTES.getApprovals));
  },
  async respond(id, input) {
    requirePin(id, input);
    return receipt(await send(() => invoke("owner_respond_approval", { id, input }), route(V1_ROUTES.postApprovalsIdRespond, id), input), id, input);
  },
  async check(id, input) {
    requirePin(id, input);
    return receipt(await send(() => invoke("owner_check_approval", { id, input }), route(V1_ROUTES.postApprovalsIdCheck, id), input), id, input);
  },
  async secrets() {
    return parseSecrets(isLiveTauri() ? await native(() => invoke("owner_list_secrets")) : await hosted("GET", V1_ROUTES.getSecretsPending));
  },
  async submitSecret(id, value) {
    requireSecret(id);
    return secretReceipt(await send(() => invoke("owner_submit_secret", { id, value }), route(V1_ROUTES.postSecretsIdSubmit, id), { value }),
      id, "submitted");
  },
  async cancelSecret(id) {
    requireSecret(id);
    return secretReceipt(await send(() => invoke("owner_cancel_secret", { id }), route(V1_ROUTES.postSecretsIdCancel, id), {}), id, "cancelled");
  },
};
