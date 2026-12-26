import { sha256Hex } from "../../sha256Hex";
import { sendDaemonWebPrompt, type DaemonThreadRecord } from "../../daemonApi";
import type { DaemonClientDeps } from "../../prompterShell";
import type { PromptRequest } from "./orchestratorPageModel";

// Keep only a fingerprint and random id across a failed send or page reload.
// In restricted webviews sessionStorage may be unavailable.
const pendingTurns = new Map<string, string>();
type Route = { model?: string; effort?: string };
const pendingRoutes = new WeakMap<File, Map<string, Route>>();

export type RecordedTurnReceipt = { clientRequestId: string; reply: Record<string, unknown> };
// Only a local update can signal a missing page. Never interpret wire data as this flag.
export const historyRefreshNeeded = Symbol("historyRefreshNeeded");

function fingerprint(value: unknown) {
  return sha256Hex(new TextEncoder().encode(JSON.stringify(value)));
}

export async function sendRecordedTurn(thread: DaemonThreadRecord, request: PromptRequest,
  deps: DaemonClientDeps & { requireCurrent?: () => void },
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
  if (file && routes) {
    routes.set(draftKey, route);
    pendingRoutes.set(file, routes);
  }
  // Keep text-only fingerprints compatible with pending turns from earlier versions.
  const { delegate_mode, ...base } = turn;
  const body = { ...base, ...route, delegate_mode };
  const key = "orbis.pendingTurn." + await fingerprint(body);
  let id = pendingTurns.get(key);
  try { id ??= sessionStorage.getItem(key) ?? undefined; } catch { /* memory only */ }
  id ??= crypto.randomUUID();
  pendingTurns.set(key, id);
  try { sessionStorage.setItem(key, id); } catch { /* memory only */ }
  // Hashing is asynchronous. Never release queued steers for a stale draft.
  deps.requireCurrent?.();
  request.onRequestId?.(id);
  const reply = await (deps.webPrompt ?? sendDaemonWebPrompt)({ ...body, client_request_id: id });
  if (reply.ok !== true && !(reply.replayed === true && reply.phase === "confirmed")) {
    throw Object.assign(new Error("Turn pending. Check the thread before retrying."), { next_action: "verify_outcome" });
  }
  // Confirmation ends the idempotency window, even if the history read fails.
  pendingTurns.delete(key);
  routes?.delete(draftKey);
  try { sessionStorage.removeItem(key); } catch { /* memory only */ }
  const receipt = { clientRequestId: id, reply };
  request.onRecorded?.();
  try {
    let saved = await deps.getThread(thread.id);
    // A launch may have succeeded before the daemon could append its receipt.
    if (reply.replayed === true && typeof reply.run_id === "string" && typeof reply.reply === "string"
        && !saved.messages.some(m => m.role === "assistant" && m.content === reply.reply)) {
      saved = (await deps.appendMessage(thread.id, { id, role: "assistant", content: reply.reply }, saved)).thread;
    }
    return { thread: saved, receipt };
  } catch {
    return { thread, receipt, refreshNeeded: true };
  }
}
