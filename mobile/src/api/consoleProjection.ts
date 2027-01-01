import type { ThreadMessage } from './contracts';
import { budgetImageGroups, historyImages, threadImages } from './threadImages';
import { extractMessageRichMedia } from './threadMedia';

// Pure projections behind the console. Nothing is cached at module level, so a
// host switch drops them with the screen that owns them.

/** Boxes whose thread is not in the list. One pass over each side. */
export function unlistedBoxes<Box extends { threadId: string }>(
  threads: readonly { id: string }[], boxes: readonly Box[]): Box[] {
  if (!boxes.length) return [];
  const listed = new Set<string>();
  for (const thread of threads) listed.add(thread.id);
  return boxes.filter(box => !listed.has(box.threadId));
}

function parseHistory(messages: readonly ThreadMessage[]) {
  return {
    messages,
    images: historyImages(messages),
    rich: messages.map(message => extractMessageRichMedia(message.content, message.metadata?.upload_ids)),
  };
}

const NO_MESSAGES: readonly ThreadMessage[] = [];

/** One per conversation. A changed reply reparses that reply, never the saved history. */
export function createConversationMedia() {
  let history = parseHistory(NO_MESSAGES);
  return (messages: readonly ThreadMessage[] = NO_MESSAGES, latest?: string) => {
    if (messages !== history.messages) history = parseHistory(messages);
    if (latest === undefined) return { groups: budgetImageGroups(history.images, []), rich: history.rich };
    return {
      groups: budgetImageGroups(history.images, threadImages(latest)),
      rich: [...history.rich, extractMessageRichMedia(latest)],
    };
  };
}
