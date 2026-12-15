import type { BacklogItem } from '../api/contracts';
import { MAIN_CONSOLE_THREAD_ID } from '../api/daemonClient';

export type Drafts = ReadonlyMap<string, string>;

export function editDraft(drafts: Drafts, id: string, text: string): Drafts {
  const next = new Map(drafts);
  if (text) next.set(id, text);
  else next.delete(id);
  return next;
}

export function approvalDraft(drafts: Drafts, threads: readonly { id: string }[],
  item: Pick<BacklogItem, 'id' | 'repo' | 'title'>) {
  const target = MAIN_CONSOLE_THREAD_ID;
  if (!threads.some(thread => thread.id === target)) {
    return { error: 'Main console is unavailable. Refresh the thread list.' };
  }
  if (drafts.has(target)) {
    return { target, error: 'Finish or clear the main console draft before preparing an approval.' };
  }
  return { target, text: 'Approve backlog item ' + item.id + ' (' + item.repo + '): ' + item.title };
}
