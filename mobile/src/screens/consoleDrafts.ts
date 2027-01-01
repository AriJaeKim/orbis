import type { BacklogItem } from '../api/contracts';
import { MAIN_CONSOLE_THREAD_ID } from '../api/daemonClient';
import type { HostController } from '../components/hostController';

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

type Boxes = NonNullable<ReturnType<HostController['snapshot']>['active']>['boxes'];

// Attached files count as an unfinished draft, even with no text.
function boxDrafts(boxes: Boxes): Drafts {
  return boxes.reduce<Drafts>((drafts, box) => {
    const { draft, uploadIds } = box.snapshot();
    return editDraft(drafts, box.threadId, draft || (uploadIds ?? []).join(' '));
  }, new Map());
}

/** Puts an approval prompt in the main console draft. Nothing is sent or approved. */
export async function prepareApprovalDraft(controller: Pick<HostController, 'snapshot' | 'select'>,
  item: Pick<BacklogItem, 'id' | 'repo' | 'title'>): Promise<{ error?: string }> {
  const key = controller.snapshot().active?.key;
  if (!key) return { error: 'No active host.' };
  const plan = () => {
    const view = controller.snapshot().active;
    if (view?.key !== key) return { error: 'The active host changed. Try again.' };
    return approvalDraft(boxDrafts(view.boxes), view.snapshot.threads, item);
  };
  const first = plan();
  if (first.error !== undefined) return { error: first.error };
  // Selecting creates the thread's outbox, which owns its saved draft.
  await controller.select(MAIN_CONSOLE_THREAD_ID);
  const next = plan();
  if (next.error !== undefined) return { error: next.error };
  const box = controller.snapshot().active?.boxes.find(entry => entry.threadId === next.target);
  if (!box) return { error: 'Main console is unavailable. Refresh the thread list.' };
  box.edit(next.text);
  return {};
}
