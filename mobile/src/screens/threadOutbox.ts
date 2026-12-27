import { InvalidDaemonResponse, type ThreadMessage } from '../api/contracts';
import { DaemonError, type DaemonClient } from '../api/daemonClient';
import { threadImages } from '../api/threadImages';
import type { DurableOutbox, OutboxItem } from '../storage/types';
import type { PendingReply } from './threadPreviews';

const MAX_AUTO_CHARS = 160;
const MAX_SENT_RECEIPTS = 5;
export const AUTO_RETRY_MS = 15_000;
let sequence = 0;

export function canSteer(text: string, uploadIds?: readonly string[]) {
  return !uploadIds?.length && !!text.trim() && text.length <= MAX_AUTO_CHARS * 2
    && Array.from(text).length <= MAX_AUTO_CHARS && !/[\r\n\u0085\u2028\u2029]/u.test(text)
    && !/attached file:|!\[|(?:^|[\s/])uploads\/att-/i.test(text) && !threadImages(text).length;
}

export type Submission = Readonly<{
  id: string; text: string; previousId?: string; uploadIds?: readonly string[];
  // A late submission must never steer a different, subsequent turn.
  steerFor?: string; probeOnBusy: boolean;
}>;
// A rejected ID can never be reused. Every other retry keeps the original ID,
// which is what lets the daemon recognize a message it already has.
export type FailedSubmission = Submission & Readonly<{ error: string; needsNewId: boolean }>;
export type Notice = Readonly<{ id: string; text: string; error?: string }>;
export type OutboxState = Readonly<{
  draft: string; revision: number; prompt?: Submission; steering?: Submission;
  /** Being written to SQLite. Nothing leaves this list for the network. */
  saving: readonly Submission[];
  queue: readonly Submission[];
  /** Written for an earlier server address. Only release('blocked') may queue these. */
  blocked: readonly Submission[];
  failed: readonly FailedSubmission[];
  sent: readonly Submission[];
  notices: readonly Notice[]; reply?: PendingReply;
  held?: 'busy' | 'unreached' | 'unconfirmed'; heldReason?: string;
}>;

const ID_CONFLICT = 'prompt_id_conflict';
const ID_CONFLICT_TEXT = 'The daemon already used this message ID for different text.';
// The client reports a lost connection and an uncoded refusal with the same class.
// Anything unrecognized needs a person, because a replay can run a turn again.
const UNREACHED = /^(?:Could not reach the daemon|The daemon took too long|Request cancelled)/;

function conflict(error: unknown, code: string) {
  return error instanceof DaemonError && error.status === 409 && error.code === code;
}
function unreached(error: unknown): error is DaemonError {
  return error instanceof DaemonError && error.status === undefined && error.code === null
    && UNREACHED.test(error.message);
}
const without = <T extends { id: string }>(items: readonly T[], id: string) => items.filter(item => item.id !== id);
const fromRow = ({ clientRequestId, prompt, uploadIds }: OutboxItem): Submission =>
  ({ id: clientRequestId, text: prompt, uploadIds, probeOnBusy: false });

export type OutboxDependencies = {
  client: Pick<DaemonClient, 'sendPrompt' | 'steerThread'>;
  durable: Pick<DurableOutbox, 'enqueue' | 'discard'>;
  /** Rows of this thread that survived an earlier process or session. */
  rows?: readonly OutboxItem[];
  /** The same thread's box from an invalidated session. Carries unsent text only. */
  previous?: ThreadOutbox;
  now?: () => number;
};

// The only sender for its thread. Every message is committed to SQLite before the
// first request and removed only once the daemon has it or the user cancels it.
// Only one prompt and one ordered steer can be in flight per thread.
export class ThreadOutbox {
  private state: OutboxState;
  private listeners = new Set<() => void>();
  private online = false;
  private forced = false;
  private disposed = false;
  private heldAt = 0;
  private saves = Promise.resolve();
  private readonly client: OutboxDependencies['client'];
  private readonly durable: OutboxDependencies['durable'];
  private readonly now: () => number;

  constructor(readonly threadId: string, { client, durable, rows = [], previous, now = Date.now }: OutboxDependencies) {
    this.client = client;
    this.durable = durable;
    this.now = now;
    const carried = previous?.snapshot();
    this.state = {
      draft: carried?.draft ?? '', revision: 0, saving: [], sent: [],
      queue: rows.filter(row => row.state === 'pending').map(fromRow),
      blocked: rows.filter(row => row.state === 'held').map(fromRow),
      failed: rows.filter(row => row.state === 'failed').map(row => ({
        ...fromRow(row), needsNewId: row.error === ID_CONFLICT,
        error: row.error === ID_CONFLICT ? ID_CONFLICT_TEXT : row.error ?? 'Not sent.',
      })),
      notices: carried?.notices.filter(item => item.error) ?? [],
    };
  }

  snapshot = () => this.state;
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };

  private update(change: Partial<OutboxState>) {
    this.state = { ...this.state, ...change };
    for (const listener of this.listeners) listener();
  }

  setOnline(online: boolean) {
    if (this.online === online) return;
    this.online = online;
    if (!online) return;
    if (this.state.held && this.state.held !== 'unconfirmed') this.release('held');
    else this.drain();
  }

  /** Called while the event stream is alive. Retries only what is safe to repeat. */
  nudge() {
    const { held } = this.state;
    if (this.online && held && held !== 'unconfirmed' && this.now() - this.heldAt >= AUTO_RETRY_MS) this.release('held');
  }

  dispose() { this.disposed = true; }

  edit = (draft: string) => this.update({ draft, revision: this.state.revision + 1 });

  submit(revision: number, previousId?: string, uploadIds?: readonly string[]) {
    const { draft, prompt, steering, queue, held, saving } = this.state;
    if (this.disposed || revision !== this.state.revision || !draft.trim()) return;
    const auto = canSteer(draft, uploadIds);
    const item: Submission = {
      id: 'saving-' + (++sequence), text: draft.trim(), previousId, uploadIds: uploadIds?.slice(),
      steerFor: auto ? prompt?.id : undefined,
      // Only a standalone submission may target a turn started elsewhere.
      probeOnBusy: auto && !prompt && !steering && !held && !queue.length && !saving.length,
    };
    // Consume the exact revision synchronously, before a second tap or any await.
    this.update({ draft: '', revision: revision + 1, saving: [...saving, item] });
    this.saves = this.saves.then(() => this.save(item));
  }

  private async save(item: Submission) {
    let id: string;
    try {
      id = await this.durable.enqueue({ threadId: this.threadId, prompt: item.text, uploadIds: item.uploadIds });
    } catch {
      this.update({
        saving: without(this.state.saving, item.id),
        notices: [...this.state.notices, { id: item.id, text: item.text, error: 'Not saved on this device and not sent.' }],
      });
      return;
    }
    this.update({ saving: without(this.state.saving, item.id), queue: [...this.state.queue, { ...item, id }] });
    this.drain();
  }

  clearReply(reply: PendingReply) {
    if (this.state.reply === reply) this.update({ reply: undefined });
  }

  dismiss(id: string) {
    this.update({ notices: without(this.state.notices, id), sent: without(this.state.sent, id) });
  }

  /** Drop a receipt once the conversation itself shows the message. */
  settle(messages: readonly ThreadMessage[]) {
    const sent = this.state.sent.filter(item => {
      const after = messages.findIndex(message => message.id === item.previousId) + 1;
      return !messages.slice(after).some(message => message.role === 'user' && message.content === item.text);
    });
    if (sent.length !== this.state.sent.length) this.update({ sent });
  }

  copyToDraft(id: string) {
    const item = this.state.notices.find(notice => notice.id === id && notice.error)
      ?? this.state.failed.find(failure => failure.id === id);
    if (item && !this.state.draft) this.edit(item.text);
  }

  /** The user asked for an attempt now, so make one even without an event stream. */
  resume = () => {
    const { prompt, steering, held } = this.state;
    if (prompt || steering || (!held && this.online)) return;
    this.forced = true;
    this.release('held');
  };

  retry = async (id: string) => {
    const item = this.state.failed.find(failure => failure.id === id);
    if (!item || this.disposed) return;
    const { error: _, needsNewId, ...rest } = item;
    const next: Submission = { ...rest, steerFor: undefined, probeOnBusy: false };
    this.update({ failed: without(this.state.failed, id) });
    if (needsNewId) {
      try {
        // Save the replacement first. A crash between the two leaves one extra
        // failed row to cancel, never a lost message.
        const fresh = await this.durable.enqueue({ threadId: this.threadId, prompt: item.text, uploadIds: item.uploadIds });
        await this.discard(id);
        this.update({ queue: [{ ...next, id: fresh }, ...this.state.queue] });
      } catch {
        this.update({ failed: [...this.state.failed, item] });
        return;
      }
    } else this.update({ queue: [next, ...this.state.queue] });
    this.forced = true;
    this.release('held');
  };

  /** A message on the wire cannot be recalled, so only unsent ones can be cancelled. */
  cancel = async (id: string) => {
    const { queue, blocked, failed } = this.state;
    const item = [...queue, ...blocked, ...failed].find(entry => entry.id === id);
    if (!item || this.disposed) return;
    const rest = without(queue, id);
    // Leave the queue before any await, so no drain can pick this message up.
    this.update({ queue: rest, blocked: without(blocked, id), failed: without(failed, id),
      ...(!rest.length && { held: undefined, heldReason: undefined }) });
    try { await this.durable.discard(id); }
    catch {
      this.update({ failed: [...this.state.failed, {
        ...item, needsNewId: false, error: 'Could not remove this message from the device.',
      }] });
    }
  };

  release(kind: 'held' | 'blocked') {
    const { blocked, queue } = this.state;
    this.update({ held: undefined, heldReason: undefined,
      ...(kind === 'blocked' && { blocked: [], queue: [...blocked, ...queue] }) });
    this.drain();
    this.forced = false;
  }

  private async discard(id: string) {
    // A row that outlives its delivery is resent with the same ID and refused as a duplicate.
    try { await this.durable.discard(id); } catch { /* The daemon already has it. */ }
  }

  private drain() {
    const { prompt, steering, queue, held } = this.state;
    const [item, ...rest] = queue;
    if (this.disposed || (!this.online && !this.forced) || held || steering || !item) return;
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
    const detail = conflict(error, ID_CONFLICT) ? ID_CONFLICT_TEXT
      : error instanceof InvalidDaemonResponse ? 'The daemon answered without a usable receipt.'
      : error instanceof Error ? error.message : 'Request failed.';
    this.update({
      failed: [...this.state.failed, {
        ...item, needsNewId: conflict(error, ID_CONFLICT), error: detail + ' Delivery unconfirmed. Check history.',
      }],
      // A pending steer can still be refused and return to the queue.
      held: this.state.queue.length || this.state.steering?.steerFor === item.id ? 'unconfirmed' : undefined,
      heldReason: undefined,
    });
  }

  private hold(item: Submission, held: 'busy' | 'unreached', heldReason?: string) {
    this.heldAt = this.now();
    this.update({ held, heldReason, queue: [{ ...item, probeOnBusy: false }, ...this.state.queue] });
  }

  private async delivered(item: Submission) {
    await this.discard(item.id);
    this.update({ sent: [...this.state.sent, item].slice(-MAX_SENT_RECEIPTS) });
  }

  private async send(item: Submission) {
    try {
      const content = await this.client.sendPrompt(this.threadId, item.text, {
        requestId: item.id, uploadIds: item.uploadIds,
      });
      await this.delivered(item);
      this.update({ reply: { content, previousId: item.previousId } });
    } catch (error) {
      if (conflict(error, 'duplicate_request_id')) await this.delivered(item);
      else if (conflict(error, 'thread_prompt_already_running')) {
        // A turn may have started on another device. No local promise tracks its end.
        if (this.online && !this.disposed && this.state.prompt?.probeOnBusy) {
          this.update({ prompt: undefined, steering: item });
          void this.steer(item);
          return;
        }
        this.hold(item, 'busy');
      } else if (unreached(error)) this.hold(item, 'unreached', error.message);
      else this.failed(item, error);
    }
    this.update({ prompt: undefined });
    this.drain();
  }

  private async steer(item: Submission) {
    try {
      await this.client.steerThread(this.threadId, item.text, item.id, item.steerFor);
      await this.discard(item.id);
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
