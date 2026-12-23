import { indexedImages, projectThread, type TranscriptMedia } from "./threadTranscript";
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
    default:
      return "system";
  }
}

export function isTokenLimitFinishReason(finishReason: string | null | undefined): boolean {
  if (!finishReason) return false;
  const normalized = finishReason.trim().toLowerCase();
  return normalized === "length" || normalized === "max_tokens";
}

type TranscriptEntry = StreamEntry & TranscriptMedia;

interface StreamSnapshot {
  thread: DaemonThreadRecord;
  messages: ReturnType<typeof projectThread>;
  deltas?: Record<string, string>;
  entries: TranscriptEntry[];
}

/** Keep only this Prompter's last projection. SSE updates replace deltas, not persisted messages. */
export function createStreamSelector() {
  let last: StreamSnapshot | undefined;
  return (thread: DaemonThreadRecord | null, delegates: readonly DaemonDelegateRun[], deltas?: Record<string, string>) => {
    const messages = thread && last?.thread === thread ? last.messages : thread ? projectThread(thread) : [];
    const entries = threadMessagesToStreamEntries(thread, delegates, deltas, last, messages);
    last = thread ? { thread, messages, deltas, entries } : undefined;
    return entries;
  };
}

/** Convert a thread's persisted messages, active SSE deltas, and child delegates into `StreamEntry[]`. */
export function threadMessagesToStreamEntries(
  thread: DaemonThreadRecord | null,
  delegates: readonly DaemonDelegateRun[] = [],
  streamingDeltas?: Record<string, string>,
  previous?: StreamSnapshot,
  messages = thread ? projectThread(thread) : [],
): TranscriptEntry[] {
  if (!thread) return [];
  const entries: TranscriptEntry[] = [];
  const last = previous?.thread.id === thread.id ? previous : undefined;
  const seenMsgIds = new Set<string>();

  for (const msg of messages) {
    seenMsgIds.add(msg.id);
    const seq = entries.length + 1;
    const delta = streamingDeltas?.[msg.id];
    if (last && last.messages[seq - 1] === msg && last.deltas?.[msg.id] === delta) {
      entries.push(last.entries[seq - 1]);
      continue;
    }
    const text = delta && delta.length > msg.content.length ? delta : msg.content;
    const isPartial = msg.role === "assistant" && (Boolean(msg.partial) || isTokenLimitFinishReason(msg.finish_reason));
    const metaObj = msg.metadata && typeof msg.metadata === "object" ? msg.metadata : null;
    const images = indexedImages(msg);
    const ragTrace = msg.role === "assistant"
      ? normalizeRagTrace(
          msg.rag_trace ?? metaObj?.rag_trace ?? msg.rag ?? metaObj?.rag,
          msg.rag_context_preview ?? metaObj?.rag_context_preview,
        )
      : null;
    entries.push({
      seq,
      kind: mapRoleToStreamKind(msg.role),
      // Keep user previews mounted when older history shifts the sequence number.
      ...(msg.role === "assistant" || msg.role === "user" ? {
        replyId: JSON.stringify([thread.id, msg.id]),
      } : {}),
      ...(msg.role === "assistant" ? {
        streaming: Boolean((msg.streaming || msg.status === "streaming" || msg.status === "running" ||
          (delta && delta.length > msg.content.length)) && !msg.finish_reason && !isPartial),
      } : {}),
      text,
      ...(images.length ? { images } : {}),
      createdAt: msg.created_at,
      ...(msg.activity?.length ? { activity: msg.activity } : {}),
      ...(isPartial ? { partial: true } : {}),
      ...(msg.finish_reason != null ? { finishReason: msg.finish_reason } : {}),
      ...(ragTrace !== null ? { ragTrace } : {}),
    });
  }

  if (streamingDeltas) {
    for (const [msgId, text] of Object.entries(streamingDeltas)) {
      if (seenMsgIds.has(msgId) || text.length === 0) continue;
      const seq = entries.length + 1;
      const replyId = JSON.stringify([thread.id, msgId]);
      const prior = last?.entries[seq - 1];
      const unchanged = last && seq > last.messages.length && prior?.replyId === replyId && prior.text === text;
      entries.push(unchanged ? prior : {
        seq,
        kind: "orchestrator",
        replyId,
        streaming: true,
        text,
      });
    }
  }

  for (const d of delegates) {
    if (d.parent_thread_id !== thread.id) continue;
    const seq = entries.length + 1;
    const text = d.summary && d.summary.trim().length > 0 ? d.summary : `${d.provider}/${d.model}`;
    const prior = last?.entries[seq - 1];
    const unchanged = prior?.agent === d.id && prior.status === d.state && prior.model === d.model && prior.text === text;
    entries.push(unchanged ? prior : { seq, kind: "delegate", agent: d.id, model: d.model, status: d.state, text });
  }

  return entries;
}
