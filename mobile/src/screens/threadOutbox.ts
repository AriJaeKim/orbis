import { DaemonError, type DaemonClient } from '../api/daemonClient';
import { threadImages } from '../api/threadImages';
import type { PendingReply } from './threadPreviews';

const MAX_AUTO_CHARS = 160;
let sequence = 0;
function requestId() {
  return 'mobile-' + Date.now().toString(36) + '-' + (++sequence).toString(36)
    + '-' + Math.random().toString(36).slice(2);
}

export function canSteer(text: string, uploadIds?: readonly string[]) {
  return !uploadIds?.length && !!text.trim() && text.length <= MAX_AUTO_CHARS * 2
    && Array.from(text).length <= MAX_AUTO_CHARS && !/[\r\n\u0085\u2028\u2029]/u.test(text)
    && !/attached file:|!\[|(?:^|[\s/])uploads\/att-/i.test(text) && !threadImages(text).length;
}

type Submission = {
  id: string; text: string; previousId?: string; uploadIds?: readonly string[];
  // A late submission must never steer a different, subsequent turn.
  steerFor?: string; probeOnBusy: boolean;
};
type Notice = { id: string; text: string; error?: string };
type State = {
  draft: string; revision: number; prompt?: Submission; steering?: Submission;
  queue: readonly Submission[]; notices: readonly Notice[]; reply?: PendingReply;
  held?: 'busy' | 'unconfirmed';
};

function conflict(error: unknown, code: string) {
  return error instanceof DaemonError && error.status === 409 && error.code === code;
}

// Owned by the console connection, not the selected conversation. Only one
// prompt and one ordered steer can be in flight per thread.
export class ThreadOutbox {
  private state: State = { draft: '', revision: 0, queue: [], notices: [] };
  private listeners = new Set<() => void>();
  private enabled = true;

  constructor(private readonly client: Pick<DaemonClient, 'sendPrompt' | 'steerThread'>,
    private readonly threadId: string) {}

  snapshot = () => this.state;
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };

  private update(change: Partial<State>) {
    this.state = { ...this.state, ...change };
    for (const listener of this.listeners) listener();
  }

  setEnabled(enabled: boolean) {
    this.enabled = enabled;
    if (enabled) this.drain();
  }

  edit = (draft: string) => this.update({ draft, revision: this.state.revision + 1 });

  submit(revision: number, previousId?: string, uploadIds?: readonly string[]) {
    const { draft, prompt, steering, queue, held } = this.state;
    if (!this.enabled || revision !== this.state.revision || !draft.trim()) return;
    const auto = canSteer(draft, uploadIds);
    const item: Submission = {
      id: requestId(), text: draft.trim(), previousId, uploadIds: uploadIds?.slice(),
      steerFor: auto ? prompt?.id : undefined,
      // Only a standalone submission may target a turn started elsewhere.
      probeOnBusy: auto && !prompt && !steering && !held && !queue.length,
    };
    // Consume the exact revision synchronously, before a second tap or any await.
    this.update({ draft: '', revision: revision + 1, queue: [...queue, item] });
    this.drain();
  }

  clearReply(reply: PendingReply) {
    if (this.state.reply === reply) this.update({ reply: undefined });
  }

  dismiss(id: string) {
    this.update({ notices: this.state.notices.filter(item => item.id !== id) });
  }

  copyToDraft(id: string) {
    const notice = this.state.notices.find(item => item.id === id);
    if (notice?.error && !this.state.draft) this.edit(notice.text);
  }

  resume = () => {
    if (this.state.prompt || this.state.steering || !this.state.held) return;
    this.update({ held: undefined });
    this.drain();
  };

  private drain() {
    const { prompt, steering, queue, held } = this.state;
    const [item, ...rest] = queue;
    if (!this.enabled || held || steering || !item) return;
    if (prompt) {
      if (item.steerFor !== prompt.id) return;
      this.update({ prompt: { ...prompt, probeOnBusy: false }, steering: item, queue: rest });
      void this.steer(item);
    } else {
      this.update({ prompt: item, queue: rest });
      void this.send(item);
    }
  }

  private failed(item: Submission, error: unknown) {
    // An ambiguous write is terminal. Only untouched items can be resumed.
    const detail = error instanceof Error ? error.message : 'Request failed.';
    const notice = { id: item.id, text: item.text, error: detail + ' Delivery unconfirmed. Check history.' };
    this.update({
      notices: [...this.state.notices, notice],
      // A pending steer can still be refused and return to the queue.
      held: this.state.queue.length || this.state.steering?.steerFor === item.id ? 'unconfirmed' : undefined,
    });
  }

  private async send(item: Submission) {
    try {
      const content = await this.client.sendPrompt(this.threadId, item.text, {
        requestId: item.id, uploadIds: item.uploadIds,
      });
      this.update({ reply: { content, previousId: item.previousId } });
    } catch (error) {
      if (conflict(error, 'thread_prompt_already_running')) {
        // A turn may have started on another device. No local promise tracks its end.
        if (this.enabled && this.state.prompt?.probeOnBusy) {
          this.update({ prompt: undefined, steering: item });
          void this.steer(item);
          return;
        }
        this.update({ held: 'busy', queue: [{ ...item, probeOnBusy: false }, ...this.state.queue] });
      } else {
        this.failed(item, error);
      }
    }
    this.update({ prompt: undefined });
    this.drain();
  }

  private async steer(item: Submission) {
    try {
      await this.client.steerThread(this.threadId, item.text, item.id, item.steerFor);
      this.update({ notices: [...this.state.notices, { id: item.id, text: item.text }] });
    } catch (error) {
      if (conflict(error, 'thread_idle') || conflict(error, 'steer_turn_mismatch')) {
        // Definitive non-admission. Keep the same ID and position, now as a turn.
        const queue = [...this.state.queue];
        // The original prompt may itself have just been refused as busy.
        const afterParent = queue.findIndex(entry => entry.id === item.steerFor) + 1;
        queue.splice(afterParent, 0, { ...item, steerFor: undefined, probeOnBusy: false });
        this.update({ queue });
      } else {
        this.failed(item, error);
      }
    }
    this.update({ steering: undefined, held: this.state.queue.length ? this.state.held : undefined });
    this.drain();
  }
}
