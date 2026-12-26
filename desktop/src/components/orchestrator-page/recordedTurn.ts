import { sha256Hex } from "../../sha256Hex";
import { sendDaemonWebPrompt, type DaemonThreadRecord } from "../../daemonApi";
import { isObj } from "../../daemonValues";
import type { DaemonClientDeps } from "../../prompterShell";
import type { PromptRequest } from "./orchestratorPageModel";

// Keep only a fingerprint and random id across a failed send or page reload.
// In restricted webviews sessionStorage may be unavailable.
const pendingTurns = new Map<string, string>();
type Route = { model?: string; effort?: string };
const pendingRoutes = new WeakMap<File, Map<string, Route>>();

export type RecordedTurnReceipt = { clientRequestId: string; reply: Record<string, unknown> };
type Confirmation = {
  threadId: string;
  createdAt: string;
  receipt: RecordedTurnReceipt;
  key: string;
  draftKey: string;
  routes?: Map<string, Route>;
  refreshing: boolean;
  appendAttempted?: boolean;
};

// Survive composer and App remounts without persisting reply contents or
// retaining a File, a React callback, or a stale page of history.
const confirmed = new Map<string, Confirmation>();
const listeners = new Set<() => void>();
export function subscribeToReceipts(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function pendingReceipt(threadId?: string | null) {
  for (const turn of confirmed.values()) {
    if (turn.threadId === threadId && !turn.refreshing) return turn.receipt.clientRequestId;
  }
}

type RecordedDeps = DaemonClientDeps & {
  requireCurrent?: () => void;
  pinnedProvider?: string;
  onHistory?: (thread: DaemonThreadRecord) => void;
};

// Both transports may scrub AlreadyExists down to HTTP 409. Count that as
// confirmation only on a retry of this exact receipt, never on a page read.
function duplicateReceipt(error: unknown, id: string, retry: boolean) {
  if (!isObj(error) || (error.message_id !== undefined && error.message_id !== id)) return false;
  const code = error.daemon_code ?? error.code;
  if (code === "AlreadyExists" || code === "already_exists") return true;
  return (retry || error.message_id === id) && (error.http_status ?? error.status) === 409 &&
    (code === "conflict" || code === "http_error" || code === undefined);
}

/** Read the latest page and repair a missing launch receipt under its original message ID. */
export async function refreshRecordedTurn(thread: DaemonThreadRecord, id: string, deps: RecordedDeps) {
  const turn = confirmed.get(id);
  if (!turn || turn.threadId !== thread.id || turn.createdAt !== thread.created_at) {
    throw new Error("This confirmation no longer belongs to the selected thread.");
  }
  const { receipt, key } = turn;
  const { reply } = receipt;
  if (turn.refreshing) return { thread, receipt, refreshNeeded: true };
  turn.refreshing = true;
  try {
    let saved = await deps.getThread(thread.id);
    if (saved.id !== thread.id || saved.created_at !== turn.createdAt) throw new Error("Thread changed.");
    if (reply.replayed === true && typeof reply.run_id === "string" && typeof reply.reply === "string"
        && !saved.messages.some(m => m.role === "assistant" && m.content === reply.reply)) {
      deps.requireCurrent?.();
      if (saved.messages.some(m => m.id === id)) throw new Error("Receipt ID mismatch.");
      const retry = !!turn.appendAttempted;
      turn.appendAttempted = true;
      try {
        const appended = await deps.appendMessage(thread.id, { id, role: "assistant", content: reply.reply }, saved);
        if (appended.message.id !== id || appended.message.content !== reply.reply) throw new Error("Receipt mismatch.");
        saved = appended.thread;
      } catch (error) {
        if (!duplicateReceipt(error, id, retry)) throw error;
      }
    }
    // A remounted view may still need to fetch a write that just finished.
    deps.requireCurrent?.();
    // Publish before retiring the receipt. A subsequent identical send can fail independently.
    deps.onHistory?.(saved);
    confirmed.delete(id);
    pendingTurns.delete(key);
    turn.routes?.delete(turn.draftKey);
    try { sessionStorage.removeItem(key); } catch { /* memory only */ }
    return { thread: saved, receipt };
  } catch {
    return { thread, receipt, refreshNeeded: true };
  } finally {
    turn.refreshing = false;
    listeners.forEach(listener => listener());
  }
}

function fingerprint(value: unknown) {
  return sha256Hex(new TextEncoder().encode(JSON.stringify(value)));
}

export async function sendRecordedTurn(thread: DaemonThreadRecord, request: PromptRequest,
  deps: RecordedDeps,
  attachments: { upload_id: string }[], model?: string, effort?: string) {
  const turn = {
    thread_id: thread.id, record_in_thread: true, prompt: request.text,
    ...(attachments.length ? {
      attachments, clarify: request.clarify, max_agents: String(request.delegate.streams),
      ...(thread.provider !== "auto" && thread.role !== "project_feed" ? { provider: thread.provider } : {}),
    } : {
      ...(request.clarify ? { clarify: true } : {}),
      ...(request.delegate.streams !== "auto" ? { max_agents: String(request.delegate.streams) } : {}),
    }),
    delegate_mode: request.delegate.mode === "all" ? "full" : request.delegate.mode,
  };
  // A defaults read may fail on retry. Keep the original resolved route for
  // the same draft, but allow explicit model, effort or file edits to start a new turn.
  const file = request.files?.[0];
  const draftKey = file ? await fingerprint([turn, request.model, request.effort, thread.model, thread.effort]) : "";
  const routes = file ? pendingRoutes.get(file) ?? new Map<string, Route>() : undefined;
  const route = routes?.get(draftKey) ?? {
    ...(model ? { model } : {}), ...(effort ? { effort } : {}),
  };
  // Keep text-only fingerprints compatible with pending turns from earlier versions.
  const { delegate_mode, ...base } = turn;
  const body = { ...base, ...route, delegate_mode };
  const key = "orbis.pendingTurn." + await fingerprint(body);
  let id = pendingTurns.get(key);
  try { id ??= sessionStorage.getItem(key) ?? undefined; } catch { /* memory only */ }
  const existing = id && confirmed.get(id);
  if (existing) {
    if (existing.key !== key || existing.createdAt !== thread.created_at) throw new Error("Check the original thread.");
    // This is a new submission, even when its text equals the previous one.
    // Only the explicit refresh action stops after repairing the old receipt.
    const previous = await refreshRecordedTurn(thread, existing.receipt.clientRequestId, deps);
    if (previous.refreshNeeded) throw new Error("Refresh the previous turn first. New prompt not sent.");
    id = undefined;
  }
  // Hashing and receipt repair are asynchronous. Never steer a stale draft.
  deps.requireCurrent?.();
  if (file && routes) {
    routes.set(draftKey, route);
    pendingRoutes.set(file, routes);
  }
  id ??= crypto.randomUUID();
  pendingTurns.set(key, id);
  try { sessionStorage.setItem(key, id); } catch { /* memory only */ }
  if (request.onRequestId) {
    request.onRequestId(id);
    deps.requireCurrent?.();
  }
  const reply = await (deps.webPrompt ?? sendDaemonWebPrompt)({
    ...body, ...(deps.pinnedProvider ? { provider: deps.pinnedProvider } : {}), client_request_id: id,
  });
  if (reply.ok !== true && !(reply.replayed === true && reply.phase === "confirmed")) {
    throw Object.assign(new Error("Turn pending. Check the thread before retrying."), { next_action: "verify_outcome" });
  }
  confirmed.set(id, { threadId: thread.id, createdAt: thread.created_at, key, routes, draftKey,
    receipt: { clientRequestId: id, reply }, refreshing: false });
  request.onRecorded?.();
  return refreshRecordedTurn(thread, id, deps);
}
