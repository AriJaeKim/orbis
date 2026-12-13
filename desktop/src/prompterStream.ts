import type { StreamEntry, StreamEntryKind } from "./components/orchestrator-page/orchestratorPageModel";
import { normalizeRagTrace } from "./components/rag-trace";
import { type DaemonDelegateRun, type DaemonThreadRecord, type ThreadMessageRole } from "./daemonApi";

function mapRoleToStreamKind(role: ThreadMessageRole): StreamEntryKind {
  switch (role) {
    case "user":
      return "user";
    case "assistant":
      return "orchestrator";
    case "delegate":
      return "delegate";
    case "system":
      return "system";
  }
}

export function isTokenLimitFinishReason(finishReason: string | null | undefined): boolean {
  if (!finishReason) return false;
  const normalized = finishReason.trim().toLowerCase();
  return normalized === "length" || normalized === "max_tokens";
}

/** Convert a thread's persisted messages, active SSE deltas, and child delegates into `StreamEntry[]`. */
export function threadMessagesToStreamEntries(
  thread: DaemonThreadRecord | null,
  delegates: readonly DaemonDelegateRun[] = [],
  streamingDeltas?: Record<string, string>,
): StreamEntry[] {
  if (!thread) return [];
  const entries: StreamEntry[] = [];
  let seq = 1;
  const seenMsgIds = new Set<string>();

  for (const msg of thread.messages) {
    seenMsgIds.add(msg.id);
    const delta = streamingDeltas?.[msg.id];
    const text = delta && delta.length > msg.content.length ? delta : msg.content;
    const isPartial = msg.role === "assistant" && (Boolean(msg.partial) || isTokenLimitFinishReason(msg.finish_reason));
    const metaObj = msg.metadata && typeof msg.metadata === "object" ? msg.metadata : null;
    const ragTrace = msg.role === "assistant"
      ? normalizeRagTrace(
          msg.rag_trace ?? metaObj?.rag_trace ?? msg.rag ?? metaObj?.rag,
          msg.rag_context_preview ?? metaObj?.rag_context_preview,
        )
      : null;
    entries.push({
      seq: seq++,
      kind: mapRoleToStreamKind(msg.role),
      ...(msg.role === "assistant" ? {
        replyId: JSON.stringify([thread.id, msg.id]),
        streaming: Boolean(delta && delta.length > msg.content.length && !msg.finish_reason && !isPartial),
      } : {}),
      text,
      createdAt: msg.created_at,
      ...(isPartial ? { partial: true } : {}),
      ...(msg.finish_reason != null ? { finishReason: msg.finish_reason } : {}),
      ...(ragTrace !== null ? { ragTrace } : {}),
    });
  }

  if (streamingDeltas) {
    for (const [msgId, text] of Object.entries(streamingDeltas)) {
      if (seenMsgIds.has(msgId) || text.length === 0) continue;
      entries.push({
        seq: seq++,
        kind: "orchestrator",
        replyId: JSON.stringify([thread.id, msgId]),
        streaming: true,
        text,
      });
    }
  }

  for (const d of delegates) {
    if (d.parent_thread_id !== thread.id) continue;
    entries.push({
      seq: seq++,
      kind: "delegate",
      agent: d.id,
      status: d.state,
      text: d.summary && d.summary.trim().length > 0 ? d.summary : `${d.provider}/${d.model}`,
    });
  }

  return entries;
}
