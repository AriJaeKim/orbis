import { threadMessagesToStreamEntries } from "../../prompterStream";
import { projectThread } from "../../threadTranscript";
import type { DaemonThreadRecord } from "../../daemonThreads";
import type { ChatMessage } from "./types";

/** Share Main Console's projection of persisted media, timestamps and activity. */
export function workbenchHistory(thread: DaemonThreadRecord | null): ChatMessage[] {
  if (!thread) return [];
  const messages = projectThread(thread);
  return threadMessagesToStreamEntries(thread, [], undefined, undefined, messages).map((entry, index) => ({
    id: entry.replyId ?? JSON.stringify([thread.id, messages[index].id]),
    role: entry.kind === "user" ? "user" : entry.kind === "orchestrator" ? "assistant" : "system",
    text: entry.text,
    clientRequestId: entry.kind === "user" ? requestId(messages[index].metadata?.client_request_id) : undefined,
    createdAt: entry.createdAt ?? thread.created_at,
    images: entry.images,
    streaming: entry.streaming,
    interrupted: entry.partial,
    ragTrace: entry.ragTrace,
  }));
}

function requestId(value: unknown) {
  return typeof value === "string" && value ? value : undefined;
}
