import type { ChatMessage } from "./types";

export interface MessageProjection {
  /// Assistant messages in transcript order (same object references as the input).
  replies: readonly ChatMessage[];
  lastUserId: string | undefined;
}

/// One pass over the transcript. Memoize on the immutable `messages` reference so draft edits never rescan it.
export function projectMessages(messages: readonly ChatMessage[]): MessageProjection {
  const replies: ChatMessage[] = [];
  let lastUserId: string | undefined;
  for (const message of messages) {
    if (message.role === "assistant") replies.push(message);
    else if (message.role === "user") lastUserId = message.id;
  }
  return { replies, lastUserId };
}
