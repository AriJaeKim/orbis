import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "../../api";
import { browserDaemonFetchJson, shouldUseBrowserDaemonTransport } from "../../browserDaemonTransport";
import { getDaemonThread } from "../../daemonThreads";
import { isObj } from "../../daemonValues";
import { V1_CLIENT } from "../../generated/v1-client";
import type { ThreadContextAction, ThreadLifecycleEvaluation, ThreadLifecycleObservation } from "../../generated/v1-lifecycle";
import type {
  BookmarkRestoreBundle,
  ClearThreadBody,
  ThreadBookmarkResponse,
  ThreadBookmarkRestoreRequest,
  ThreadBookmarkSaveRequest,
  ThreadBookmarkSaveResponse,
  ThreadClearResponse,
} from "../../generated/v1-threads";
import type {
  AutoClearTrigger,
  ThreadHealthResponse,
  ThreadProfilePatch,
  ThreadProfileResponse,
} from "../../generated/v1-work";

export interface ParsedThreadKey {
  key: string;
  kind: "orbis" | "t3";
  nativeId: string | null;
}

export interface LifecycleClient {
  getProfile: (threadKey: string) => Promise<ThreadProfileResponse>;
  patchProfile: (threadKey: string, patch: ThreadProfilePatch) => Promise<ThreadProfileResponse>;
  getHealth: (threadKey: string) => Promise<ThreadHealthResponse>;
  getBookmark: (threadKey: string) => Promise<ThreadBookmarkResponse>;
  saveBookmark: (threadKey: string, req: ThreadBookmarkSaveRequest) => Promise<ThreadBookmarkSaveResponse>;
  clearThread: (nativeId: string, body: ClearThreadBody) => Promise<ThreadClearResponse>;
  restoreBookmark: (threadKey: string, req: ThreadBookmarkRestoreRequest) => Promise<BookmarkRestoreBundle>;
  evaluateLifecycle: (threadKey: string, obs: ThreadLifecycleObservation) => Promise<ThreadLifecycleEvaluation>;
  getNativeThread: (nativeId: string) => Promise<unknown>;
}

const useBrowser = () => shouldUseBrowserDaemonTransport(isLiveTauri());

export function parseThreadKey(raw: string): ParsedThreadKey {
  const value = String(raw || "").trim();
  if (!value) throw new Error("Thread key is required (orbis:<id> or t3:<id>)");
  if (value.startsWith("t3:")) {
    const inner = value.slice(3);
    if (
      !inner
      || inner.length > 256
      || inner.includes("..")
      || (inner.includes("%") && !inner.startsWith("thread:delegated-task:"))
      || !/^[a-zA-Z0-9](?:[a-zA-Z0-9:_.-]|%3A)*$/.test(inner)
    ) {
      throw new Error("Invalid t3 thread key");
    }
    return { key: value, kind: "t3", nativeId: null };
  }
  const bare = value.startsWith("orbis:") ? value.slice(6) : value;
  if (!/^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/.test(bare)) {
    throw new Error("Invalid orbis thread key");
  }
  return { key: `orbis:${bare}`, kind: "orbis", nativeId: bare };
}

export async function changeThreadContext(threadId: string, action: ThreadContextAction) {
  const { key, kind } = parseThreadKey(threadId);
  const result = useBrowser()
    ? await V1_CLIENT.postThreadsIdContext(
      (method, path) => browserDaemonFetchJson({
        method, path, body: { action }, requireSchemaVersion: true,
        timeoutMs: kind === "t3" ? 30_000 : undefined,
      }),
      key,
    )
    : await invoke<unknown>("daemon_change_thread_context", { threadKey: key, action });
  if (!isObj(result) || result.error || result.schema_version !== 1 || result.thread_key !== key ||
      result.action !== action || (kind === "t3" && !(typeof result.run_id === "string" && result.run_id.trim())) ||
      (action === "clear_and_restore" && !(typeof result.bookmark_sha256 === "string" && /^[0-9a-f]{64}$/.test(result.bookmark_sha256)))) {
    throw new Error("Context change unconfirmed. Check this thread before retrying.");
  }
}

export function initialThreadSelection(activeId: string): {
  raw: string;
  parsed: ParsedThreadKey | null;
  error: string;
} {
  const active = activeId.trim();
  if (!active) {
    return { raw: "orbis:main-console", parsed: parseThreadKey("orbis:main-console"), error: "" };
  }
  try {
    const parsed = parseThreadKey(active);
    return { raw: parsed.key, parsed, error: "" };
  } catch (err) {
    return { raw: active, parsed: null, error: err instanceof Error ? err.message : "Invalid thread key" };
  }
}

export function errorHttpStatus(err: unknown): number | null {
  if (!isObj(err)) return null;
  for (const key of ["http_status", "status"]) {
    const v = err[key];
    if (typeof v === "number" && Number.isInteger(v)) return v;
  }
  return null;
}

export function errorDaemonCode(err: unknown): string | null {
  if (!isObj(err)) return null;
  if (typeof err.daemon_code === "string" && err.daemon_code) return err.daemon_code;
  if (isObj(err.data) && isObj(err.data.error) && typeof err.data.error.code === "string") {
    return err.data.error.code;
  }
  return null;
}

export function formatLifecycleError(err: unknown): string {
  if (err instanceof Error && err.message) return err.message;
  if (isObj(err)) {
    const status = errorHttpStatus(err);
    const code = errorDaemonCode(err);
    const msg = typeof err.message === "string" && err.message ? err.message : code || "Request failed";
    if (status !== null && code) return `HTTP ${status} · ${code}: ${msg}`;
    if (status !== null) return `HTTP ${status} · ${msg}`;
    if (code) return `${code}: ${msg}`;
    return msg;
  }
  return String(err || "Request failed");
}

export function isPolicyConflictError(err: unknown): boolean {
  const code = errorDaemonCode(err);
  if (code !== null) return code === "invalid_effective_policy";
  const status = errorHttpStatus(err);
  const msg = formatLifecycleError(err);
  return status === 409 || /\b409\b/.test(msg) || msg.includes("invalid_effective_policy");
}

export function isRestoreInFlightError(err: unknown): boolean {
  const code = errorDaemonCode(err);
  return code === "restore_already_in_flight" || formatLifecycleError(err).includes("restore_already_in_flight");
}

export function isValidationError(err: unknown): boolean {
  const status = errorHttpStatus(err);
  const code = errorDaemonCode(err);
  const msg = formatLifecycleError(err);
  return status === 400 || (code !== null && code.startsWith("invalid_")) || /\b400\b/.test(msg) || msg.includes("invalid_");
}

export function validProfileResponse(p: unknown, expectedKey: string): p is ThreadProfileResponse {
  return isObj(p) && p.thread_key === expectedKey && isObj(p.overrides) && isObj(p.effective_policy);
}

export function validHealthResponse(h: unknown, expectedKey: string): h is ThreadHealthResponse {
  return isObj(h) && h.thread_key === expectedKey;
}

export function validBookmarkResponse(b: unknown, expectedKey: string): b is ThreadBookmarkResponse {
  if (!isObj(b) || b.thread_key !== expectedKey) return false;
  if (b.bookmark == null && b.content_sha256 == null) return true;
  return (
    isObj(b.bookmark)
    && b.bookmark.thread_key === expectedKey
    && typeof b.content_sha256 === "string"
    && b.content_sha256.trim().length > 0
    && b.bookmark.content_sha256 === b.content_sha256
  );
}

export function validClearResponse(c: unknown, nativeId: string): c is ThreadClearResponse {
  if (!isObj(c) || !isObj(c.thread) || c.thread.id !== nativeId) return false;
  const events = Array.isArray(c.thread.clear_events) ? c.thread.clear_events : null;
  const lastEvent = events && events.length > 0 ? events[events.length - 1] : null;
  const handoffId = isObj(lastEvent) && typeof lastEvent.handoff_message_id === "string"
    ? lastEvent.handoff_message_id.trim()
    : "";
  const msgs = Array.isArray(c.thread.messages) ? c.thread.messages : null;
  return Boolean(handoffId && msgs && msgs.length === 1 && isObj(msgs[0]) && msgs[0].id === handoffId);
}

export function lastNativeMessageId(data: unknown, nativeId: string): string {
  const root = isObj(data) && isObj(data.thread) ? data.thread : data;
  if (!isObj(root) || root.id !== nativeId) return "";
  const msgs = isObj(data) && Array.isArray(data.messages)
    ? data.messages
    : Array.isArray(root.messages)
      ? root.messages
      : null;
  if (!msgs || msgs.length === 0) return "";
  const last = msgs[msgs.length - 1];
  return isObj(last) && typeof last.id === "string" ? last.id.trim() : "";
}

export function splitList(raw: string): string[] {
  return String(raw || "")
    .split(/\r?\n|,/)
    .map((item) => item.trim())
    .filter(Boolean);
}

export function decodeTrigger(value: AutoClearTrigger | null | undefined): { mode: string; minutes: string } {
  if (typeof value === "string") return { mode: value, minutes: "" };
  if (value && typeof value === "object" && Number.isFinite(value.after_idle_minutes)) {
    return { mode: "after_idle_minutes", minutes: String(value.after_idle_minutes) };
  }
  return { mode: "", minutes: "" };
}

export function encodeTrigger(mode: string, minutesRaw: string): AutoClearTrigger | null {
  if (!mode) return null;
  if (mode === "after_task_handoff" || mode === "at_95_full" || mode === "manual_only") return mode;
  if (mode === "after_idle_minutes") {
    const mins = Number(minutesRaw);
    if (!Number.isInteger(mins) || mins < 1) {
      throw new Error("Idle minutes must be a positive integer");
    }
    return { after_idle_minutes: mins };
  }
  throw new Error("Unsupported auto-clear trigger");
}

export function runtimeBookmarkSha(obj: unknown): string {
  if (!isObj(obj) || !isObj(obj.runtime)) return "";
  return typeof obj.runtime.last_bookmark_sha === "string" ? obj.runtime.last_bookmark_sha.trim() : "";
}

export const defaultLifecycleClient: LifecycleClient = {
  async getProfile(threadKey) {
    if (useBrowser()) {
      return V1_CLIENT.getThreadsIdProfile(
        (method, path) => browserDaemonFetchJson({ method, path, requireSchemaVersion: true }),
        threadKey,
      ) as unknown as Promise<ThreadProfileResponse>;
    }
    return invoke<ThreadProfileResponse>("daemon_get_thread_profile", { threadKey });
  },
  async patchProfile(threadKey, payload) {
    if (useBrowser()) {
      return V1_CLIENT.patchThreadsIdProfile(
        (method, path) => browserDaemonFetchJson({ method, path, body: payload, requireSchemaVersion: true }),
        threadKey,
      ) as unknown as Promise<ThreadProfileResponse>;
    }
    return invoke<ThreadProfileResponse>("daemon_patch_thread_profile", { threadKey, payload });
  },
  async getHealth(threadKey) {
    if (useBrowser()) {
      return V1_CLIENT.getThreadsIdHealth(
        (method, path) => browserDaemonFetchJson({ method, path, requireSchemaVersion: true }),
        threadKey,
      ) as unknown as Promise<ThreadHealthResponse>;
    }
    return invoke<ThreadHealthResponse>("daemon_get_thread_health", { threadKey });
  },
  async getBookmark(threadKey) {
    if (useBrowser()) {
      return V1_CLIENT.getThreadsIdBookmark(
        (method, path) => browserDaemonFetchJson({ method, path, requireSchemaVersion: true }),
        threadKey,
      ) as unknown as Promise<ThreadBookmarkResponse>;
    }
    return invoke<ThreadBookmarkResponse>("daemon_get_thread_bookmark", { threadKey });
  },
  async saveBookmark(threadKey, payload) {
    if (useBrowser()) {
      return V1_CLIENT.postThreadsIdBookmark(
        (method, path) => browserDaemonFetchJson({ method, path, body: payload, requireSchemaVersion: true }),
        threadKey,
      ) as unknown as Promise<ThreadBookmarkSaveResponse>;
    }
    return invoke<ThreadBookmarkSaveResponse>("daemon_save_thread_bookmark", { threadKey, payload });
  },
  async clearThread(nativeId, payload) {
    if (useBrowser()) {
      return V1_CLIENT.postThreadsIdClear(
        (method, path) => browserDaemonFetchJson({ method, path, body: payload, requireSchemaVersion: true }),
        nativeId,
      ) as unknown as Promise<ThreadClearResponse>;
    }
    return invoke<ThreadClearResponse>("daemon_clear_thread", { threadId: nativeId, payload });
  },
  async restoreBookmark(threadKey, payload) {
    if (useBrowser()) {
      return V1_CLIENT.postThreadsIdRestore(
        (method, path) => browserDaemonFetchJson({ method, path, body: payload, requireSchemaVersion: true }),
        threadKey,
      ) as unknown as Promise<BookmarkRestoreBundle>;
    }
    return invoke<BookmarkRestoreBundle>("daemon_restore_thread_bookmark", { threadKey, payload });
  },
  async evaluateLifecycle(threadKey, payload) {
    if (useBrowser()) {
      return V1_CLIENT.postThreadsIdLifecycleEvaluate(
        (method, path) => browserDaemonFetchJson({ method, path, body: payload, requireSchemaVersion: false }),
        threadKey,
      ) as unknown as Promise<ThreadLifecycleEvaluation>;
    }
    return invoke<ThreadLifecycleEvaluation>("daemon_evaluate_thread_lifecycle", { threadKey, payload });
  },
  async getNativeThread(nativeId) {
    return getDaemonThread(nativeId);
  },
};
