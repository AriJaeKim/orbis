// API helper for `/v1/colab/*` routes in `fw-daemon`.
// Routes through Tauri `daemon_panel_request` when running inside Tauri desktop,
// and uses same-origin `fetch` with `credentials: "same-origin"` in browser daemon mode.
// Strictly matches `ColabStartRequest` (`#[serde(deny_unknown_fields)]`) and
// `ColabSettingsRequest`, and unwraps structured `{ error: { code, message } }`
// responses so `[object Object]` can never render.
import { isLiveTauri } from "../../api";
import { apiJson } from "../../panelWorkbench/panelFeeds";

export const COLAB_STATUS_PATH = "/v1/colab/status";
export const COLAB_START_PATH = "/v1/colab/start";
export const COLAB_STOP_PATH = "/v1/colab/stop";
export const COLAB_SETTINGS_PATH = "/v1/colab/settings";
export const COLAB_FETCH_TIMEOUT_MS = 15_000;
export const COLAB_CONTROLS_CARD_ID = "colab-controls";

export const COLAB_GPU_TIERS = ["t4", "l4", "a100", "g4", "h100"] as const;
export type ColabGpuTier = (typeof COLAB_GPU_TIERS)[number];

export const COLAB_GPU_TIER_LABELS: Readonly<Record<ColabGpuTier, string>> = {
  t4: "T4",
  l4: "L4",
  a100: "A100",
  g4: "G4",
  h100: "H100",
};

export const DEFAULT_COLAB_GPU_TIER: ColabGpuTier = "l4";

export const COLAB_RUNTIME_STATES = ["running", "stopped", "starting", "stopping", "unknown"] as const;
export type ColabRuntimeState = (typeof COLAB_RUNTIME_STATES)[number];

export interface ColabStatusSnapshot {
  status: ColabRuntimeState;
  gpu_tier: ColabGpuTier | null;
  model: string | null;
  settled_cu: number | null;
  daily_settled_cu: number | null;
  cap_cu: number | null;
  daily_cu_cap: number | null;
  idle_timeout_s: number | null;
  always_active: boolean | null;
}

export const UNKNOWN_COLAB_STATUS: Readonly<ColabStatusSnapshot> = {
  status: "unknown",
  gpu_tier: null,
  model: null,
  settled_cu: null,
  daily_settled_cu: null,
  cap_cu: null,
  daily_cu_cap: null,
  idle_timeout_s: null,
  always_active: null,
};

export type FetchLike = (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>;

const FRIENDLY_ERROR_MESSAGES: Readonly<Record<string, string>> = {
  colab_controller_unavailable: "Colab controller is unavailable or not configured.",
  cu_budget_unknown: "Colab CU budget is unknown; refusing startup fail-closed.",
  cu_cap_reached: "Colab CU cap reached.",
  colab_state_conflict: "Colab runtime is busy with another transition.",
  invalid_request: "Invalid Colab control request.",
  colab_internal_error: "Colab controller encountered an internal error.",
};

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function nonEmptyString(value: unknown): string | null {
  return typeof value === "string" && value.trim().length > 0 ? value.trim() : null;
}

function finiteNonNegative(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : null;
}

function finitePositive(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) && value > 0 ? value : null;
}

/**
 * Safely unwraps any structured daemon error (`{ error: { code, message } }`,
 * `{ error: string }`, `{ code, message }`, `Error`, or arbitrary unknown) into
 * a clean human-readable string. Guaranteed never to return `"[object Object]"`.
 */
export function unwrapDaemonError(payload: unknown, httpStatus?: number): string {
  const fallback = httpStatus ? `Colab request failed (HTTP ${httpStatus}).` : "Colab request failed.";

  if (typeof payload === "string") {
    const trimmed = payload.trim();
    if (trimmed.length > 0 && trimmed !== "[object Object]") return trimmed;
    return fallback;
  }

  if (payload instanceof Error) {
    const msg = nonEmptyString(payload.message);
    if (msg && msg !== "[object Object]") return msg;
    return fallback;
  }

  if (!isRecord(payload)) {
    return fallback;
  }

  const errField = payload.error;
  if (typeof errField === "string") {
    const msg = nonEmptyString(errField);
    if (msg && msg !== "[object Object]") return msg;
  }

  if (isRecord(errField)) {
    const code = nonEmptyString(errField.code);
    const message = nonEmptyString(errField.message);
    if (message && code) {
      return `${message} (${code})`;
    }
    if (message) {
      return message;
    }
    if (code === "cu_cap_reached") {
      const settled = finiteNonNegative(errField.settled_cu);
      const cap = finiteNonNegative(errField.cap_cu);
      if (settled !== null && cap !== null) {
        return `Colab CU cap reached (${settled.toFixed(1)} / ${cap.toFixed(1)} CU).`;
      }
    }
    if (code) {
      return FRIENDLY_ERROR_MESSAGES[code] ?? `Daemon error: ${code}`;
    }
  }

  const daemonCode = nonEmptyString(payload.daemon_code);
  if (daemonCode && Object.prototype.hasOwnProperty.call(FRIENDLY_ERROR_MESSAGES, daemonCode)) {
    return FRIENDLY_ERROR_MESSAGES[daemonCode];
  }
  const topMessage = nonEmptyString(payload.message);
  const topCode = daemonCode ?? nonEmptyString(payload.code);
  if (topMessage && topCode) return `${topMessage} (${topCode})`;
  if (topMessage) return topMessage;
  if (topCode) return FRIENDLY_ERROR_MESSAGES[topCode] ?? `Daemon error: ${topCode}`;

  return fallback;
}

export function normalizeColabStatus(raw: unknown): ColabStatusSnapshot {
  if (!isRecord(raw)) {
    return { ...UNKNOWN_COLAB_STATUS };
  }
  const statusVal =
    typeof raw.status === "string" && (COLAB_RUNTIME_STATES as readonly string[]).includes(raw.status)
      ? (raw.status as ColabRuntimeState)
      : "unknown";
  const tierVal =
    typeof raw.gpu_tier === "string" && (COLAB_GPU_TIERS as readonly string[]).includes(raw.gpu_tier)
      ? (raw.gpu_tier as ColabGpuTier)
      : null;

  return {
    status: statusVal,
    gpu_tier: tierVal,
    model: nonEmptyString(raw.model),
    settled_cu: finiteNonNegative(raw.settled_cu),
    daily_settled_cu: finiteNonNegative(raw.daily_settled_cu),
    cap_cu: finiteNonNegative(raw.cap_cu),
    daily_cu_cap: finitePositive(raw.daily_cu_cap),
    idle_timeout_s:
      typeof raw.idle_timeout_s === "number" && Number.isInteger(raw.idle_timeout_s) && raw.idle_timeout_s >= 0
        ? raw.idle_timeout_s
        : null,
    always_active: typeof raw.always_active === "boolean" ? raw.always_active : null,
  };
}

async function colabRequest(
  path: string,
  init: { method: "GET" | "POST" | "PATCH"; body?: Record<string, unknown> },
  fetchImpl?: FetchLike,
): Promise<ColabStatusSnapshot> {
  if (!fetchImpl && isLiveTauri()) {
    try {
      const reply = await apiJson(init.method, path, init.body);
      return normalizeColabStatus(reply);
    } catch (err) {
      throw new Error(unwrapDaemonError(err));
    }
  }
  const doFetch = fetchImpl ?? fetch;
  const controller = typeof AbortController === "function" ? new AbortController() : null;
  const timer = controller ? setTimeout(() => controller.abort(), COLAB_FETCH_TIMEOUT_MS) : null;

  const headers: Record<string, string> = { Accept: "application/json" };
  let serialized: string | undefined;
  if (init.body !== undefined) {
    headers["Content-Type"] = "application/json";
    serialized = JSON.stringify(init.body);
  }

  let response: Response;
  try {
    response = await doFetch(path, {
      method: init.method,
      headers,
      credentials: "same-origin",
      ...(serialized !== undefined ? { body: serialized } : {}),
      ...(controller ? { signal: controller.signal } : {}),
    });
  } catch (err) {
    throw new Error(unwrapDaemonError(err));
  } finally {
    if (timer !== null) clearTimeout(timer);
  }

  let parsed: unknown = null;
  try {
    parsed = await response.json();
  } catch {
    if (!response.ok) {
      throw new Error(unwrapDaemonError(null, response.status));
    }
    throw new Error("Colab daemon returned unreadable JSON.");
  }

  if (!response.ok) {
    throw new Error(unwrapDaemonError(parsed, response.status));
  }

  return normalizeColabStatus(parsed);
}

/** `GET /v1/colab/status` */
export function fetchColabStatus(fetchImpl?: FetchLike): Promise<ColabStatusSnapshot> {
  return colabRequest(COLAB_STATUS_PATH, { method: "GET" }, fetchImpl);
}

/**
 * `POST /v1/colab/start` with exact `{"tier": tier}` body
 * (matches `ColabStartRequest` `#[serde(deny_unknown_fields)]`).
 */
export function startColabRuntime(
  tier: ColabGpuTier,
  fetchImpl?: FetchLike,
): Promise<ColabStatusSnapshot> {
  if (!(COLAB_GPU_TIERS as readonly string[]).includes(tier)) {
    return Promise.reject(new Error(`Unsupported GPU tier "${String(tier)}".`));
  }
  return colabRequest(COLAB_START_PATH, { method: "POST", body: { tier } }, fetchImpl);
}

/** `POST /v1/colab/stop` */
export function stopColabRuntime(fetchImpl?: FetchLike): Promise<ColabStatusSnapshot> {
  return colabRequest(COLAB_STOP_PATH, { method: "POST" }, fetchImpl);
}

/** `PATCH /v1/colab/settings` with exact `{"always_active": alwaysActive}` body. */
export function updateColabAlwaysActive(
  alwaysActive: boolean,
  fetchImpl?: FetchLike,
): Promise<ColabStatusSnapshot> {
  return colabRequest(
    COLAB_SETTINGS_PATH,
    { method: "PATCH", body: { always_active: Boolean(alwaysActive) } },
    fetchImpl,
  );
}
