// Same-origin cookie-authenticated browser HTTP transport for fw-daemon (:8444 web-UI cutover).
// Used only when running outside Tauri (!isLiveTauri()) on an http:/https: origin hosted by fw-daemon.
// Fails closed to unreachable/unauthorized/malformed errors and bounds 401 cookie-refresh retries to 1.

import type {
  AppendThreadMessageRequest,
  AppendThreadMessageResponse,
  CreateDelegateRequest,
  CreateDelegateResponse,
  CreateThreadRequest,
  DaemonClientError,
  DaemonDelegateRun,
  DaemonErrorCode,
  DaemonLiveView,
  DaemonNextAction,
  DaemonThreadPage,
  DaemonThreadRecord,
  HarnessPromptRequest,
  HarnessPromptResponse,
  ThreadChange,
} from "./daemonApi";
import { V1_ROUTES } from "./generated/v1-client";
import { sanitizeRegistry, sanitizeView } from "./registry";
import {
  PROVIDERS_SCHEMA_VERSION,
  type ProviderConfig,
  type ProviderEntry,
  type ProviderPacing,
  type ProviderRegistryEnvelopeV1,
  type ProvidersPacingView,
} from "./types";

/** Default timeout for standard same-origin JSON API requests. */
export const BROWSER_FETCH_TIMEOUT_MS = 10_000;
/** Fast probe timeout for GET /v1/health so unreachable origins fall back to Demo mode promptly. */
export const BROWSER_HEALTH_TIMEOUT_MS = 2_500;
/** Extended timeout for prompt execution endpoints (POST /api/prompt, POST /v1/harness/prompt). */
export const BROWSER_PROMPT_TIMEOUT_MS = 120_000;
/** Timeout for the GET / session-cookie refresh call after a 401 response. */
export const BROWSER_COOKIE_REFRESH_TIMEOUT_MS = 5_000;
/** Hard upper bound on 401 cookie-refresh retries per request (prevents infinite auth loops). */
export const BROWSER_AUTH_REFRESH_MAX_RETRIES = 1;
/** TTL for caching the /v1/health daemon probe result in milliseconds. */
export const BROWSER_HEALTH_CACHE_TTL_MS = 10_000;

export const HTTP_STATUS_UNAUTHORIZED = 401;
export const DAEMON_SERVICE_NAME = "fw-daemon";
export const DAEMON_API_SCHEMA_VERSION = 1;
export const THREAD_PAGE_MAX_BYTES = 768 * 1024;
export const MAX_RESOURCE_ID_LEN = 64;

export const ROUTE_COOKIE_REFRESH = "/";
export const ROUTE_HEALTH = "/v1/health";
export const ROUTE_DASHBOARD_SNAPSHOT = "/v1/dashboard/snapshot";
export const ROUTE_PROVIDERS = "/v1/providers";
export const ROUTE_THREADS = "/v1/threads";
export const ROUTE_DELEGATES = "/v1/delegates";
export const ROUTE_WEB_PROMPT = "/api/prompt";
export const ROUTE_ATTACHMENTS = V1_ROUTES.postAttachments;
export const ROUTE_TRANSCRIBE = V1_ROUTES.postTranscribe;
export const ROUTE_HARNESS_PROMPT = "/v1/harness/prompt";
export const ROUTE_SCHEDULES = "/v1/schedules";
export const ROUTE_SCHEDULES_PREVIEW = "/v1/schedules/preview";

const RESOURCE_ID_PATTERN = /^[a-zA-Z0-9][a-zA-Z0-9_-]*$/;
const HEX_CURSOR_PATTERN = /^[0-9a-fA-F]+$/;
const WINDOWS_RESERVED_NAMES = new Set([
  "CON", "PRN", "AUX", "NUL",
  "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
  "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
]);

export interface DaemonHealthResponse {
  schema_version: number;
  ok: boolean;
  service: string;
  version?: string;
}

export interface DaemonDashboardSnapshotResponse {
  schema_version: number;
  captured_at?: string;
  status: Record<string, unknown> | null;
  pacing: Record<string, unknown> | null;
  providers: unknown;
}

export interface WebPromptRequest {
  prompt: string;
  thread_id?: string;
  provider?: string;
  model?: string;
  target?: string;
  [key: string]: unknown;
}

export interface BrowserScheduleRequest {
  operation: "list" | "create" | "edit" | "delete" | "run" | "preview";
  id?: string;
  payload?: unknown;
}

type JsonObject = Record<string, unknown>;

function isObj(v: unknown): v is JsonObject {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

export function isValidResourceId(id: string): boolean {
  if (!id || id.length > MAX_RESOURCE_ID_LEN || !RESOURCE_ID_PATTERN.test(id)) {
    return false;
  }
  return !WINDOWS_RESERVED_NAMES.has(id.toUpperCase());
}

function makeClientError(
  code: DaemonErrorCode,
  nextAction: DaemonNextAction,
  message: string,
  daemonCode?: string,
): DaemonClientError {
  return daemonCode
    ? { code, daemon_code: daemonCode, next_action: nextAction, message }
    : { code, next_action: nextAction, message };
}

function extractDaemonCode(body: unknown): string | undefined {
  if (!isObj(body)) return undefined;
  const errField = body.error;
  if (isObj(errField) && typeof errField.code === "string" && errField.code.length > 0) {
    return errField.code;
  }
  if (typeof body.code === "string" && body.code.length > 0) {
    return body.code;
  }
  return undefined;
}

/** True when running inside a browser document served over http: or https: with Fetch available. */
export function isBrowserHostedOrigin(): boolean {
  if (typeof window === "undefined" || typeof fetch !== "function") return false;
  const protocol = window.location?.protocol;
  return protocol === "http:" || protocol === "https:";
}

/** True when browser HTTP transport should be used instead of Tauri invoke(). */
export function shouldUseBrowserDaemonTransport(isTauriRuntime: boolean): boolean {
  return !isTauriRuntime && isBrowserHostedOrigin();
}

interface ProbeCacheEntry {
  reachable: boolean;
  checkedAtMs: number;
}

let probeCache: ProbeCacheEntry | null = null;
let probeInFlight: Promise<boolean> | null = null;

/** Clears cached /v1/health probe state (primarily for tests and explicit reconnects). */
export function resetBrowserDaemonProbeCache(): void {
  probeCache = null;
  probeInFlight = null;
}

/** Synchronous check for whether the last /v1/health probe confirmed a live fw-daemon host. */
export function isBrowserDaemonActive(): boolean {
  return isBrowserHostedOrigin() && probeCache !== null && probeCache.reachable;
}

async function fetchWithTimeout(
  url: string,
  init: RequestInit,
  timeoutMs: number,
): Promise<Response> {
  const controller = typeof AbortController === "function" ? new AbortController() : null;
  const timer = controller ? setTimeout(() => controller.abort(), timeoutMs) : null;
  try {
    return await fetch(url, {
      ...init,
      credentials: "same-origin",
      ...(controller ? { signal: controller.signal } : {}),
    });
  } finally {
    if (timer !== null) clearTimeout(timer);
  }
}

interface BrowserJsonRequestOptions {
  method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
  path: string;
  body?: unknown;
  timeoutMs?: number;
  requireSchemaVersion?: boolean;
  allowAuthRefresh?: boolean;
}

/**
 * Execute one same-origin cookie-authenticated JSON request against fw-daemon.
 * On HTTP 401, refreshes the session cookie via `GET /` (`credentials: "same-origin"`)
 * and retries at most `BROWSER_AUTH_REFRESH_MAX_RETRIES` (1) time.
 */
export async function browserDaemonFetchJson(options: BrowserJsonRequestOptions): Promise<JsonObject> {
  const {
    method,
    path,
    body,
    timeoutMs = BROWSER_FETCH_TIMEOUT_MS,
    requireSchemaVersion = true,
    allowAuthRefresh = true,
  } = options;

  if (typeof fetch !== "function") {
    throw makeClientError("unreachable", "check_status", "Browser fetch API is unavailable.");
  }

  const headers: Record<string, string> = { Accept: "application/json" };
  let serializedBody: string | undefined;
  if (body !== undefined) {
    headers["Content-Type"] = "application/json";
    try {
      serializedBody = JSON.stringify(body);
    } catch {
      throw makeClientError("invalid_input", "configure", "Request payload could not be serialized.");
    }
  }

  const maxAttempts = allowAuthRefresh ? BROWSER_AUTH_REFRESH_MAX_RETRIES + 1 : 1;
  let response: Response | null = null;

  for (let attempt = 0; attempt < maxAttempts; attempt += 1) {
    try {
      response = await fetchWithTimeout(
        path,
        {
          method,
          headers,
          ...(serializedBody !== undefined ? { body: serializedBody } : {}),
        },
        timeoutMs,
      );
    } catch {
      const nextAction: DaemonNextAction = method === "POST" ? "verify_outcome" : "check_status";
      throw makeClientError("unreachable", nextAction, "The Fleet Watch daemon did not answer in time.");
    }

    if (response.status === HTTP_STATUS_UNAUTHORIZED && attempt < maxAttempts - 1) {
      try {
        await fetchWithTimeout(
          ROUTE_COOKIE_REFRESH,
          { method: "GET" },
          BROWSER_COOKIE_REFRESH_TIMEOUT_MS,
        );
      } catch {
        throw makeClientError("unreachable", "check_status", "The Fleet Watch daemon did not answer during session refresh.");
      }
      continue;
    }

    break;
  }

  if (response === null) {
    throw makeClientError("unreachable", "check_status", "The Fleet Watch daemon did not answer.");
  }

  if (response.status === HTTP_STATUS_UNAUTHORIZED) {
    throw makeClientError("unauthorized", "configure", "The Fleet Watch daemon refused this session.");
  }

  let parsed: unknown = null;
  try {
    parsed = await response.json();
  } catch {
    if (!response.ok) {
      throw makeClientError("http_error", "check_status", `The Fleet Watch daemon reported HTTP ${response.status}.`);
    }
    throw makeClientError("malformed_response", "check_status", "The Fleet Watch daemon returned unreadable data.");
  }

  if (!response.ok) {
    const daemonCode = extractDaemonCode(parsed);
    throw makeClientError(
      "http_error",
      "check_status",
      `The Fleet Watch daemon reported HTTP ${response.status}.`,
      daemonCode,
    );
  }

  if (!isObj(parsed)) {
    throw makeClientError("malformed_response", "check_status", "The Fleet Watch daemon returned an unexpected payload.");
  }

  if (requireSchemaVersion && parsed.schema_version !== DAEMON_API_SCHEMA_VERSION) {
    throw makeClientError(
      "schema_mismatch",
      "configure",
      "This window does not match the running Fleet Watch daemon.",
    );
  }

  return parsed;
}

/** `GET /v1/health` -> verifies the same-origin host is `fw-daemon`. */
export async function browserGetHealth(): Promise<DaemonHealthResponse> {
  const obj = await browserDaemonFetchJson({
    method: "GET",
    path: ROUTE_HEALTH,
    timeoutMs: BROWSER_HEALTH_TIMEOUT_MS,
    requireSchemaVersion: true,
    allowAuthRefresh: false,
  });
  if (typeof obj.ok !== "boolean" || typeof obj.service !== "string") {
    throw makeClientError("malformed_response", "check_status", "Malformed daemon health payload.");
  }
  return {
    schema_version: DAEMON_API_SCHEMA_VERSION,
    ok: obj.ok,
    service: obj.service,
    ...(typeof obj.version === "string" ? { version: obj.version } : {}),
  };
}

/**
 * Probes `GET /v1/health` on same-origin http:/https: hosts to detect a live `fw-daemon`.
 * Fails closed to `false` when unreachable, non-daemon, or outside a hosted browser origin,
 * preserving Demo mode cleanly.
 */
export async function probeBrowserDaemon(options?: { force?: boolean; nowMs?: number }): Promise<boolean> {
  if (!isBrowserHostedOrigin()) return false;
  const nowMs = options?.nowMs ?? Date.now();
  if (!options?.force && probeCache !== null && nowMs - probeCache.checkedAtMs < BROWSER_HEALTH_CACHE_TTL_MS) {
    return probeCache.reachable;
  }
  if (probeInFlight !== null && !options?.force) {
    return probeInFlight;
  }
  const run = (async () => {
    try {
      const health = await browserGetHealth();
      const reachable = health.ok === true && health.service === DAEMON_SERVICE_NAME;
      probeCache = { reachable, checkedAtMs: options?.nowMs ?? Date.now() };
      return reachable;
    } catch {
      probeCache = { reachable: false, checkedAtMs: options?.nowMs ?? Date.now() };
      return false;
    } finally {
      probeInFlight = null;
    }
  })();
  probeInFlight = run;
  return run;
}

/** `GET /v1/dashboard/snapshot` -> atomic status, pacing, and providers capture. */
export async function browserGetDashboardSnapshot(): Promise<DaemonDashboardSnapshotResponse> {
  const obj = await browserDaemonFetchJson({
    method: "GET",
    path: ROUTE_DASHBOARD_SNAPSHOT,
    requireSchemaVersion: true,
  });
  return {
    schema_version: DAEMON_API_SCHEMA_VERSION,
    ...(typeof obj.captured_at === "string" ? { captured_at: obj.captured_at } : {}),
    status: isObj(obj.status) ? obj.status : null,
    pacing: isObj(obj.pacing) ? obj.pacing : null,
    providers: obj.providers ?? null,
  };
}

/** Adapts `GET /v1/dashboard/snapshot` into the `DaemonLiveView` shape used by `daemonApi.ts`. */
export async function browserGetDaemonLiveView(): Promise<DaemonLiveView> {
  const snap = await browserGetDashboardSnapshot();
  return {
    source: "live",
    fallback_reason: null,
    status: snap.status,
    pacing: snap.pacing,
    providers: snap.providers,
    snapshot: null,
  };
}

const KNOWN_PROVIDER_METERS: Readonly<Record<string, string>> = {
  anthropic: "claude",
  claude: "claude",
  openai: "codex",
  codex: "codex",
};

function knownMeterFor(providerId: string): string | null {
  return KNOWN_PROVIDER_METERS[providerId] ?? null;
}

/** `GET /v1/providers` -> validated schema-v1 provider registry envelope. */
export async function browserGetProvidersRegistry(): Promise<ProviderRegistryEnvelopeV1> {
  const obj = await browserDaemonFetchJson({
    method: "GET",
    path: ROUTE_PROVIDERS,
    requireSchemaVersion: true,
  });
  const raw = obj.providers;
  if (raw !== null && raw !== undefined && !isObj(raw)) {
    throw makeClientError("malformed_response", "check_status", "Malformed providers payload.");
  }
  const envelope =
    isObj(raw) && typeof raw.ok === "boolean" && isObj(raw.providers) && Array.isArray(raw.errors)
      ? raw
      : {
          schema_version: PROVIDERS_SCHEMA_VERSION,
          ok: true,
          source: "present",
          providers: isObj(raw) ? raw : {},
          errors: [],
        };
  return sanitizeRegistry(envelope);
}

/** Adapts `GET /v1/providers` into the `ProviderConfig` shape used by `api.providers()`. */
export async function browserGetProviderConfig(): Promise<ProviderConfig> {
  const registry = await browserGetProvidersRegistry();
  const providers: ProviderEntry[] = Object.keys(registry.providers)
    .sort()
    .map((id) => {
      const p = registry.providers[id];
      const meter = knownMeterFor(id);
      return {
        id: p.id,
        name: p.display_name ?? p.id,
        meter_source: meter,
        metered: !p.unmetered && meter !== null,
        auth_mode: p.auth_mode === "api_key" ? "api_key_env" : p.auth_mode,
        key_env_names: p.api_key_env ? [p.api_key_env] : [],
        burn_policy: p.burn_model_policy,
      };
    });
  const meters = Array.from(
    new Set(providers.map((p) => p.meter_source).filter((m): m is string => m !== null)),
  );
  return { providers, meters, config_found: providers.length > 0 };
}

/** Adapts `GET /v1/providers` into the sanitized `ProvidersPacingView` shape used by `api.providersPacing()`. */
export async function browserGetProvidersPacing(): Promise<ProvidersPacingView> {
  const registry = await browserGetProvidersRegistry();
  const pacing: ProviderPacing[] = registry.ok
    ? Object.keys(registry.providers)
        .sort()
        .map((id) => {
          const p = registry.providers[id];
          const configured = !p.enabled ? "hold" : p.burn_mode ? "burn" : "normal";
          return {
            provider_id: id,
            configured_mode: configured,
            mode: configured,
            session_override: false,
            meter_source: knownMeterFor(id),
            unmetered: p.unmetered,
          };
        })
    : [];
  return sanitizeView({ registry, pacing, overrides_persisted: false });
}

/** `GET /v1/threads` -> returns the threads array. */
export async function browserListThreads(): Promise<DaemonThreadRecord[]> {
  const obj = await browserDaemonFetchJson({
    method: "GET",
    path: ROUTE_THREADS,
    requireSchemaVersion: true,
  });
  if (!Array.isArray(obj.threads)) {
    throw makeClientError("malformed_response", "check_status", "Malformed threads list payload.");
  }
  return obj.threads as DaemonThreadRecord[];
}

/** `POST /v1/threads` -> creates a thread and returns the thread object. */
export async function browserCreateThread(payload: CreateThreadRequest): Promise<DaemonThreadRecord> {
  const obj = await browserDaemonFetchJson({
    method: "POST",
    path: ROUTE_THREADS,
    body: payload,
    requireSchemaVersion: true,
  });
  if (!isObj(obj.thread)) {
    throw makeClientError("malformed_response", "check_status", "Malformed created thread payload.");
  }
  return obj.thread as unknown as DaemonThreadRecord;
}

export async function browserChangeThread(id: string, change: ThreadChange): Promise<unknown> {
  if (!isValidResourceId(id)) {
    throw makeClientError("invalid_input", "configure", "Invalid thread identifier.");
  }
  const obj = await browserDaemonFetchJson({
    method: change.type === "update" ? "PATCH" : "DELETE",
    path: `${ROUTE_THREADS}/${encodeURIComponent(id)}`,
    body: change.type === "update" ? change.patch : undefined,
    requireSchemaVersion: true,
  });
  return change.type === "update" ? obj.thread : obj;
}

/** `GET /v1/threads/{id}` -> returns the thread object. */
export async function browserGetThread(id: string): Promise<DaemonThreadRecord> {
  if (!isValidResourceId(id)) {
    throw makeClientError("invalid_input", "configure", "Invalid thread identifier.");
  }
  const obj = await browserDaemonFetchJson({
    method: "GET",
    path: `${ROUTE_THREADS}/${encodeURIComponent(id)}`,
    requireSchemaVersion: true,
  });
  if (!isObj(obj.thread)) {
    throw makeClientError("malformed_response", "check_status", "Malformed thread payload.");
  }
  return obj.thread as unknown as DaemonThreadRecord;
}

/** `GET /v1/threads/{id}?max_bytes=...(&cursor=...)` -> returns one bounded transcript page. */
export async function browserGetThreadPage(
  id: string,
  cursor: string | null = null,
): Promise<DaemonThreadPage> {
  if (!isValidResourceId(id)) {
    throw makeClientError("invalid_input", "configure", "Invalid thread identifier.");
  }
  let path = `${ROUTE_THREADS}/${encodeURIComponent(id)}?max_bytes=${THREAD_PAGE_MAX_BYTES}`;
  if (cursor !== null) {
    if (!HEX_CURSOR_PATTERN.test(cursor)) {
      throw makeClientError("invalid_input", "configure", "Invalid thread page cursor.");
    }
    path += `&cursor=${encodeURIComponent(cursor)}`;
  }
  const obj = await browserDaemonFetchJson({
    method: "GET",
    path,
    requireSchemaVersion: true,
  });
  if (
    !isObj(obj.thread) ||
    (obj.older_cursor !== null && typeof obj.older_cursor !== "string") ||
    typeof obj.has_more !== "boolean"
  ) {
    throw makeClientError("malformed_response", "check_status", "Malformed thread page payload.");
  }
  return {
    thread: obj.thread as unknown as DaemonThreadRecord,
    older_cursor: obj.older_cursor as string | null,
    has_more: obj.has_more,
  };
}

/** `POST /v1/threads/{id}/messages` -> appends a message and returns `{ message, thread }`. */
export async function browserAppendThreadMessage(
  id: string,
  payload: AppendThreadMessageRequest,
): Promise<AppendThreadMessageResponse> {
  if (!isValidResourceId(id)) {
    throw makeClientError("invalid_input", "configure", "Invalid thread identifier.");
  }
  const obj = await browserDaemonFetchJson({
    method: "POST",
    path: `${ROUTE_THREADS}/${encodeURIComponent(id)}/messages`,
    body: payload,
    requireSchemaVersion: true,
  });
  if (!isObj(obj.message) || !isObj(obj.thread)) {
    throw makeClientError("malformed_response", "check_status", "Malformed append message payload.");
  }
  return {
    message: obj.message as unknown as AppendThreadMessageResponse["message"],
    thread: obj.thread as unknown as DaemonThreadRecord,
  };
}

/** `GET /v1/delegates` -> returns the delegates array. */
export async function browserListDelegates(): Promise<DaemonDelegateRun[]> {
  const obj = await browserDaemonFetchJson({
    method: "GET",
    path: ROUTE_DELEGATES,
    requireSchemaVersion: true,
  });
  if (!Array.isArray(obj.delegates)) {
    throw makeClientError("malformed_response", "check_status", "Malformed delegates list payload.");
  }
  return obj.delegates as DaemonDelegateRun[];
}

/** `POST /v1/delegates` -> launches a delegate and returns `{ delegate, command_plan? }`. */
export async function browserCreateDelegate(payload: CreateDelegateRequest): Promise<CreateDelegateResponse> {
  const obj = await browserDaemonFetchJson({
    method: "POST",
    path: ROUTE_DELEGATES,
    body: payload,
    requireSchemaVersion: true,
  });
  if (!isObj(obj.delegate)) {
    throw makeClientError("malformed_response", "check_status", "Malformed created delegate payload.");
  }
  const { schema_version: _ignored, ...rest } = obj;
  return rest as unknown as CreateDelegateResponse;
}

/** `GET /v1/delegates/{id}` -> returns the delegate object. */
export async function browserGetDelegate(id: string): Promise<DaemonDelegateRun> {
  if (!isValidResourceId(id)) {
    throw makeClientError("invalid_input", "configure", "Invalid delegate identifier.");
  }
  const obj = await browserDaemonFetchJson({
    method: "GET",
    path: `${ROUTE_DELEGATES}/${encodeURIComponent(id)}`,
    requireSchemaVersion: true,
  });
  if (!isObj(obj.delegate)) {
    throw makeClientError("malformed_response", "check_status", "Malformed delegate payload.");
  }
  return obj.delegate as unknown as DaemonDelegateRun;
}

/** `POST /v1/delegates/{id}/cancel` -> cancels a delegate and returns the updated object. */
export async function browserCancelDelegate(id: string, reason?: string): Promise<DaemonDelegateRun> {
  if (!isValidResourceId(id)) {
    throw makeClientError("invalid_input", "configure", "Invalid delegate identifier.");
  }
  const obj = await browserDaemonFetchJson({
    method: "POST",
    path: `${ROUTE_DELEGATES}/${encodeURIComponent(id)}/cancel`,
    body: reason !== undefined ? { reason } : undefined,
    requireSchemaVersion: true,
  });
  if (!isObj(obj.delegate)) {
    throw makeClientError("malformed_response", "check_status", "Malformed cancelled delegate payload.");
  }
  return obj.delegate as unknown as DaemonDelegateRun;
}

/** `POST /api/prompt` -> sends a web-host prompt request (defaults `provider` to `"auto"` when omitted). */
export async function browserSendWebPrompt(payload: WebPromptRequest): Promise<JsonObject> {
  const provider =
    typeof payload.provider === "string" && payload.provider.trim().length > 0
      ? payload.provider.trim()
      : "auto";
  return browserDaemonFetchJson({
    method: "POST",
    path: ROUTE_WEB_PROMPT,
    body: { ...payload, provider },
    timeoutMs: BROWSER_PROMPT_TIMEOUT_MS,
    requireSchemaVersion: false,
  });
}

export interface UploadedAttachment {
  upload_id: string;
  saved_path: string;
  name: string;
  ext: string;
  size: number;
}

/** POST ROUTE_ATTACHMENTS -> saves a base64 `data_url` and returns an `upload_id` for ROUTE_WEB_PROMPT. */
export async function browserUploadAttachment(dataUrl: string, name?: string): Promise<UploadedAttachment> {
  const obj = await browserDaemonFetchJson({
    method: "POST",
    path: ROUTE_ATTACHMENTS,
    body: name ? { data_url: dataUrl, name } : { data_url: dataUrl },
    timeoutMs: BROWSER_PROMPT_TIMEOUT_MS,
    requireSchemaVersion: false,
  });
  if (typeof obj.upload_id !== "string") {
    throw makeClientError("malformed_response", "check_status", "Malformed attachment upload payload.");
  }
  return obj as unknown as UploadedAttachment;
}

/** POST ROUTE_TRANSCRIBE -> transcript text; rejects with the daemon error when no backend is configured. */
export async function browserTranscribeAudio(dataUrl: string): Promise<string> {
  const obj = await browserDaemonFetchJson({
    method: "POST",
    path: ROUTE_TRANSCRIBE,
    body: { data_url: dataUrl },
    timeoutMs: BROWSER_PROMPT_TIMEOUT_MS,
    requireSchemaVersion: false,
  });
  if (typeof obj.text !== "string") {
    throw makeClientError("malformed_response", "check_status", "Malformed transcription payload.");
  }
  return obj.text;
}

/** `POST /v1/harness/prompt` -> sends a harness prompt request. */
export async function browserSendHarnessPrompt(payload: HarnessPromptRequest): Promise<HarnessPromptResponse> {
  const obj = await browserDaemonFetchJson({
    method: "POST",
    path: ROUTE_HARNESS_PROMPT,
    body: payload,
    timeoutMs: BROWSER_PROMPT_TIMEOUT_MS,
    requireSchemaVersion: true,
  });
  if (typeof obj.request_id !== "string") {
    throw makeClientError("malformed_response", "check_status", "Malformed harness prompt payload.");
  }
  const { schema_version: _ignored, ...rest } = obj;
  return rest as unknown as HarnessPromptResponse;
}

function scheduleItemPath(id: string | undefined): string {
  if (!id || !isValidResourceId(id) || id === "preview") {
    throw makeClientError("invalid_input", "configure", "Invalid schedule identifier.");
  }
  return `${ROUTE_SCHEDULES}/${encodeURIComponent(id)}`;
}

/** `GET /v1/schedules` */
export function browserListSchedules(): Promise<JsonObject> {
  return browserDaemonFetchJson({
    method: "GET",
    path: ROUTE_SCHEDULES,
    requireSchemaVersion: true,
  });
}

/** `POST /v1/schedules` */
export function browserCreateSchedule(payload: unknown): Promise<JsonObject> {
  return browserDaemonFetchJson({
    method: "POST",
    path: ROUTE_SCHEDULES,
    body: payload,
    requireSchemaVersion: true,
  });
}

/** `PATCH /v1/schedules/{id}` */
export async function browserPatchSchedule(id: string, payload: unknown): Promise<JsonObject> {
  return browserDaemonFetchJson({
    method: "PATCH",
    path: scheduleItemPath(id),
    body: payload,
    requireSchemaVersion: true,
  });
}

/** `DELETE /v1/schedules/{id}` */
export async function browserDeleteSchedule(id: string): Promise<JsonObject> {
  return browserDaemonFetchJson({
    method: "DELETE",
    path: scheduleItemPath(id),
    requireSchemaVersion: true,
  });
}

/** `POST /v1/schedules/{id}/run` */
export async function browserRunSchedule(id: string): Promise<JsonObject> {
  return browserDaemonFetchJson({
    method: "POST",
    path: `${scheduleItemPath(id)}/run`,
    body: {},
    requireSchemaVersion: true,
  });
}

/** `POST /v1/schedules/preview` */
export function browserPreviewSchedule(payload: unknown): Promise<JsonObject> {
  return browserDaemonFetchJson({
    method: "POST",
    path: ROUTE_SCHEDULES_PREVIEW,
    body: payload,
    requireSchemaVersion: true,
  });
}

/** Dispatches a `scheduleClient` operation over the same-origin browser HTTP transport. */
export function browserScheduleRequest(req: BrowserScheduleRequest): Promise<JsonObject> {
  switch (req.operation) {
    case "list":
      return browserListSchedules();
    case "create":
      return browserCreateSchedule(req.payload);
    case "edit":
      return browserPatchSchedule(req.id ?? "", req.payload);
    case "delete":
      return browserDeleteSchedule(req.id ?? "");
    case "run":
      return browserRunSchedule(req.id ?? "");
    case "preview":
      return browserPreviewSchedule(req.payload);
  }
}
