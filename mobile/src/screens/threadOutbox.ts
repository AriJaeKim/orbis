import { InvalidDaemonResponse, type DeliveredMode, type ThreadMessage } from '../api/contracts';
import { DaemonError, type DaemonClient } from '../api/daemonClient';
import { threadImages } from '../api/threadImages';
import { permanentRejection, UNBOUND_STEER, unboundSteer } from '../storage/durableOutbox';
import type { DurableOutbox, OutboxItem, Requeued } from '../storage/types';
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
  steerFor?: string; probeOnBusy: boolean; steer?: boolean; deliveredMode?: DeliveredMode;
  /** Set on a held message the device could not delete. It is still held. */
  discardFailed?: boolean;
}>;
// A rejected ID can never be reused. Every other retry keeps the original ID,
// which is what lets the daemon recognize a message it already has.
export type FailedSubmission = Submission & Readonly<{ error: string; needsNewId: boolean }>;
export type Notice = Readonly<{ id: string; text: string; error?: string; deliveredMode?: DeliveredMode }>;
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

export const DISCARD_FAILED = 'Could not remove this message from the device.';
const ID_CONFLICTS = new Set(['prompt_id_conflict', 'client_request_id_conflict', 'prompt_id_already_used']);
const ID_CONFLICT_TEXT = 'The daemon already used this message ID. Retry sends it with a new one.';
const UNCONFIRMED = ' Delivery unconfirmed. Check history.';
const NOT_PERSISTED = ' Could not record this on the device. It can send again after a restart.';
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
function idConflict(error: unknown): string | undefined {
  return error instanceof DaemonError && error.status === 409 && ID_CONFLICTS.has(error.code ?? '')
    ? error.code! : undefined;
}
// The daemon said no, or already says the outcome is uncertain in its own words.
// A timeout, an uncoded conflict and a 5xx leave open whether the turn ran.
const AMBIGUOUS_4XX = [408, 409];
function selfExplanatory(error: unknown) {
  if (!(error instanceof DaemonError)) return false;
  const { status = 0, code } = error;
  return permanentRejection(error) || code === 'prompt_outcome_unknown'
    || (status >= 400 && status < 500 && !AMBIGUOUS_4XX.includes(status));
}
const without = <T extends { id: string }>(items: readonly T[], id: string) => items.filter(item => item.id !== id);
const fromRow = ({ clientRequestId, prompt, uploadIds, deliveryMode, expectedRequestId }: OutboxItem): Submission =>
  ({ id: clientRequestId, text: prompt, uploadIds, probeOnBusy: false,
    ...(deliveryMode === 'steer' && { steer: true, steerFor: expectedRequestId ?? undefined }) });
function failedRow(row: OutboxItem): FailedSubmission {
  const needsNewId = ID_CONFLICTS.has(row.error ?? '');
  // flush() stores a bare code. This class stores the sentence it showed.
  const error = needsNewId ? ID_CONFLICT_TEXT
    : !row.error ? 'Not sent.' : /^[a-z\d_]+$/.test(row.error) ? 'Failed: ' + row.error + '.' : row.error;
  return { ...fromRow(row), needsNewId, error };
}

export type OutboxDependencies = {
  client: Pick<DaemonClient, 'sendPrompt' | 'steerThread'>;
  durable: Pick<DurableOutbox, 'enqueue' | 'discard' | 'markFailed' | 'requeue' | 'setDelivery' | 'resumeThread'>;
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
  private timer?: ReturnType<typeof setTimeout>;
  private persisting: Promise<unknown> = Promise.resolve();
  private saves = Promise.resolve();
  private readonly client: OutboxDependencies['client'];
  private readonly durable: OutboxDependencies['durable'];
  private readonly now: () => number;

  constructor(readonly threadId: string, { client, durable, rows = [], previous, now = Date.now }: OutboxDependencies) {
    this.client = client;
    this.durable = durable;
    this.now = now;
    const carried = previous?.snapshot();
    // A failure that could not be written, such as one that raced the switch, still counts.
    const unwritten = (row: OutboxItem) =>
      row.state === 'pending' ? carried?.failed.find(item => item.id === row.clientRequestId) : undefined;
    const stranded = rows.filter(row => unboundSteer(row) && !unwritten(row));
    const queue = rows.filter(row => row.state === 'pending' && !unwritten(row) && !unboundSteer(row)).map(fromRow);
    this.state = {
      draft: carried?.draft ?? '', revision: 0, saving: [], sent: [], queue,
      blocked: rows.filter(row => row.state === 'held').map(fromRow),
      failed: rows.flatMap(row => row.state === 'failed' ? failedRow(row) : unwritten(row)
        ?? (stranded.includes(row) ? { ...fromRow(row), needsNewId: false, error: UNBOUND_STEER } : [])),
      // Follow-ups must not overtake a stranded steer without the user.
      held: rows.some(row => row.unconfirmed || unwritten(row)) || (stranded.length && queue.length)
        ? 'unconfirmed' : undefined,
      notices: carried?.notices.filter(item => item.error) ?? [],
    };
    for (const row of rows) {
      const item = unwritten(row);
      if (item) void this.persistFailure(item.id, item.needsNewId ? 'prompt_id_conflict' : item.error);
    }
    for (const row of stranded) void this.persistFailure(row.clientRequestId, UNBOUND_STEER);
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
    if (!online) return clearTimeout(this.timer);
    if (this.state.held && this.state.held !== 'unconfirmed') this.release('held');
    else this.drain();
  }

  /** Called while the event stream is alive. Retries only what is safe to repeat. */
  nudge() {
    const { held } = this.state;
    if (this.online && held && held !== 'unconfirmed' && this.now() - this.heldAt >= AUTO_RETRY_MS) this.release('held');
  }

  dispose() {
    this.disposed = true;
    this.listeners.clear();
    clearTimeout(this.timer);
  }

  edit = (draft: string) => this.update({ draft, revision: this.state.revision + 1 });

  submit(revision: number, previousId?: string, uploadIds?: readonly string[]) {
    const { draft, prompt, steering, queue, held, saving } = this.state;
    if (this.disposed || revision !== this.state.revision || !draft.trim()) return;
    const auto = canSteer(draft, uploadIds);
    const item: Submission = {
      id: 'saving-' + (++sequence), text: draft.trim(), previousId, uploadIds: uploadIds?.slice(),
      steerFor: auto ? prompt?.id : undefined,
      // Persist an immediately eligible steer in the insert itself. A follow-up
      // behind queued work is still a prompt until it actually gets a turn.
      steer: auto && !!prompt && !steering && !held && !queue.length && !saving.length,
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
      id = await this.durable.enqueue({ threadId: this.threadId, prompt: item.text, uploadIds: item.uploadIds,
        deliveryMode: item.steer ? 'steer' : 'prompt', expectedRequestId: item.steerFor });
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
  resume = async () => {
    const { prompt, steering, held } = this.state;
    if (this.disposed || prompt || steering || (!held && this.online)) return;
    if (held === 'unconfirmed') {
      try { await this.durable.resumeThread(this.threadId); }
      catch { return; }
    }
    this.forced = true;
    this.release('held');
  };

  retry = async (id: string) => {
    const item = this.state.failed.find(failure => failure.id === id);
    if (!item || this.disposed) return;
    const { error: _, needsNewId, ...rest } = item;
    this.update({ failed: without(this.state.failed, id) });
    const known = new Set(this.state.failed.map(failure => failure.id));
    // Until this is written, a restart keeps the message failed.
    let requeued: Requeued;
    try { requeued = await this.durable.requeue(id, needsNewId); }
    catch {
      this.update({ failed: [...this.state.failed, item] });
      return;
    }
    const queue = [...this.state.queue];
    const after = queue.reduce((end, entry, index) => requeued.ahead.includes(entry.id) ? index + 1 : end, 0);
    queue.splice(after, 0, { ...rest, id: requeued.id, probeOnBusy: false });
    // A pause this device could not record, or one raised during the write, is unknown to SQLite.
    const unrecorded = this.state.failed.some(failure => !known.has(failure.id) || failure.error.endsWith(NOT_PERSISTED));
    if (requeued.paused || (unrecorded && this.state.held === 'unconfirmed')) {
      clearTimeout(this.timer);
      this.update({ queue, held: 'unconfirmed', heldReason: undefined });
      return;
    }
    this.update({ queue });
    this.forced = true;
    this.release('held');
  };

  /**
   * A message on the wire cannot be recalled, so only unsent ones can be cancelled.
   * Resolves false when the device could not delete it.
   */
  cancel = async (id: string): Promise<boolean> => {
    const { queue, blocked, failed } = this.state;
    if (this.disposed) return true;
    if (blocked.some(entry => entry.id === id)) return this.cancelHeld(id);
    const failure = failed.find(entry => entry.id === id);
    const item = failure ?? queue.find(entry => entry.id === id);
    if (!item) return true;
    const rest = without(queue, id);
    const paused = this.state.held === 'unconfirmed';
    const releasePause = paused && !rest.length && !this.state.saving.length && !this.state.steering;
    const unsaved = this.unsaved(id);
    // Leave the queue before any await, so no drain can pick this message up.
    this.update({ queue: rest, failed: without(failed, id),
      ...(!rest.length && this.state.held !== 'unconfirmed' && { held: undefined, heldReason: undefined }) });
    try {
      if (paused && this.state.saving.length) await this.saves;
      await this.durable.discard(id, paused || unsaved ? {
        threadId: this.threadId, action: releasePause && !unsaved ? 'release' : 'keep',
      } : undefined);
    } catch {
      this.update({ failed: [...this.state.failed,
        { ...item, needsNewId: failure?.needsNewId ?? false, error: DISCARD_FAILED }] });
      if (!failure || failure.error.endsWith(NOT_PERSISTED)) void this.persistFailure(id, DISCARD_FAILED);
      return false;
    }
    if (releasePause) this.release('held');
    return true;
  };

  // Nothing sends a held message, so it stays held until it is really gone. As a
  // failed one, Retry would send it to an address nobody confirmed.
  private async cancelHeld(id: string) {
    try { await this.durable.discard(id); }
    catch {
      this.update({ blocked: this.state.blocked.map(item => item.id === id ? { ...item, discardFailed: true } : item) });
      return false;
    }
    this.update({ blocked: without(this.state.blocked, id) });
    return true;
  }

  release(kind: 'held' | 'blocked') {
    const { blocked, queue } = this.state;
    const paused = kind === 'blocked' && this.state.held === 'unconfirmed';
    this.update({ ...(!paused && { held: undefined, heldReason: undefined }),
      ...(kind === 'blocked' && { blocked: [], queue: [...blocked, ...queue] }) });
    this.drain();
    this.forced = false;
  }

  private async discard(id: string, releasePause = false) {
    if (releasePause) {
      // Both changes commit together. An ended session keeps the pause.
      try { return await this.durable.discard(id, { threadId: this.threadId, action: 'release' }); }
      catch { /* Still remove the delivered row below. */ }
    } else if (this.state.held === 'unconfirmed' || this.unsaved()) {
      // This row may be the only durable evidence of the pause. Once the saves land,
      // hand it to what is still queued, or a restart sends that without Resume.
      await this.saves;
      // If the handover fails, keep this row: it may be all that holds the pause. After
      // Resume it is sent again with the same ID and refused as a duplicate.
      try { await this.durable.discard(id, { threadId: this.threadId, action: 'keep' }); }
      catch { /* The pause stays where it is. */ }
      return;
    }
    // A row that outlives its delivery is resent with the same ID and refused as a duplicate.
    try { await this.durable.discard(id); } catch { /* The daemon already has it. */ }
  }

  private drain() {
    const { prompt, steering, queue, held } = this.state;
    const [item, ...rest] = queue;
    if (this.disposed || (!this.online && !this.forced) || held || steering || !item) return;
    if (prompt && item.steerFor !== prompt.id) return;
    if (prompt || item.steer) {
      this.update({ prompt: prompt && { ...prompt, probeOnBusy: false }, steering: item, queue: rest });
      void this.steer(item);
    } else {
      this.update({ prompt: item, queue: rest });
      void this.send(item);
    }
  }

  // notSent: the daemon never got this message, or definitively refused it.
  private failed(item: Submission, error: unknown, notSent = false) {
    const conflictCode = idConflict(error);
    const detail = conflictCode ? ID_CONFLICT_TEXT
      : error instanceof InvalidDaemonResponse ? 'The daemon answered without a usable receipt.'
      : error instanceof Error ? error.message : 'Request failed.';
    const text = detail + (selfExplanatory(error) ? '' : notSent ? ' Not sent.' : UNCONFIRMED);
    // The write of an earlier failure may still fail. Then only this row can hold its pause.
    const paused = this.state.held === 'unconfirmed' || this.unsaved();
    this.update({
      failed: [...this.state.failed, { ...item, needsNewId: !!conflictCode, error: text }],
      // A pending steer can still be refused and return to the queue.
      held: this.state.queue.length || this.state.saving.length || this.state.steering?.steerFor === item.id ? 'unconfirmed' : undefined,
      heldReason: undefined,
    });
    void this.persistFailure(item.id, conflictCode ?? text, paused);
  }

  // Storage runs one write at a time, so a Retry or Cancel tapped now lands after this.
  private persistFailure(id: string, error: string, paused = false) {
    const write = this.durable.markFailed(id, error, paused || this.state.held === 'unconfirmed').catch(() => {
      this.update({ failed: this.state.failed.map(item =>
        item.id === id && !item.error.endsWith(NOT_PERSISTED) ? { ...item, error: item.error + NOT_PERSISTED } : item) });
    });
    this.persisting = Promise.all([this.persisting, write]);
  }

  /** An unsaved failure is sent again after a restart unless another row keeps its pause. */
  private unsaved = (except?: string) => this.state.failed.some(item => item.id !== except && item.error.endsWith(NOT_PERSISTED));

  private async failuresSaved() {
    for (let seen; seen !== this.persisting;) await (seen = this.persisting);
    return !this.unsaved();
  }

  private hold(item: Submission, held: 'busy' | 'unreached', heldReason?: string) {
    this.heldAt = this.now();
    const queue = [...this.state.queue];
    const afterParent = queue.findIndex(entry => entry.id === item.steerFor) + 1;
    queue.splice(afterParent, 0, { ...item, probeOnBusy: false });
    if (this.state.held === 'unconfirmed') {
      this.update({ queue });
      return;
    }
    this.update({ held, heldReason, queue });
    clearTimeout(this.timer);
    // A healthy stream can stay silent for minutes, so nudge() alone is not enough.
    // Offline and paused boxes keep no timer. setOnline(true) retries them.
    if (this.online && !this.disposed) this.timer = setTimeout(() => {
      if (this.state.held && this.state.held !== 'unconfirmed') this.release('held');
    }, AUTO_RETRY_MS);
  }

  private async delivered(item: Submission) {
    await this.discard(item.id);
    this.update({ sent: [...this.state.sent, item].slice(-MAX_SENT_RECEIPTS) });
  }

  private async send(item: Submission) {
    try {
      let deliveredMode: DeliveredMode | undefined;
      const content = await this.client.sendPrompt(this.threadId, item.text, {
        requestId: item.id, uploadIds: item.uploadIds, onDelivery: mode => { deliveredMode = mode; },
      });
      await this.delivered({ ...item, deliveredMode });
      this.update({ reply: { content, previousId: item.previousId } });
    } catch (error) {
      if (conflict(error, 'duplicate_request_id')) await this.delivered(item);
      else if (conflict(error, 'thread_prompt_already_running')) {
        // A turn may have started on another device. No local promise tracks its end.
        if (this.online && !this.disposed && this.state.prompt?.probeOnBusy) {
          const steer = { ...item, steer: true, probeOnBusy: false };
          // Take the steering slot before any await, so no follow-up can pass this message.
          this.update({ prompt: undefined, steering: steer });
          try { await this.durable.setDelivery(item.id, 'steer'); }
          catch (failure) {
            this.update({ steering: undefined });
            this.failed(item, failure, true);
            this.drain();
            return;
          }
          if (!this.disposed) void this.steer(steer);
          return;
        }
        this.hold(item, 'busy');
      } else if (error instanceof DaemonError && error.code === 'prompt_pending') this.hold(item, 'busy', error.message);
      else if (unreached(error)) this.hold(item, 'unreached', error.message);
      else this.failed(item, error);
    }
    this.update({ prompt: undefined });
    this.drain();
  }

  private async steer(item: Submission) {
    // Set when a pause covered this follow-up and nothing else is waiting on it.
    let release = false;
    const finalPause = () => this.state.held === 'unconfirmed'
      && !this.state.queue.length && !this.state.saving.length;
    let transmitting = false;
    try {
      if (!item.steer) {
        await this.durable.setDelivery(item.id, 'steer', item.steerFor);
        if (this.disposed) return;
        item = { ...item, steer: true };
      }
      transmitting = true;
      const { status } = await this.client.steerThread(this.threadId, item.text, item.id, item.steerFor);
      const atomic = await this.failuresSaved() && finalPause();
      // Drop the hold before the await, so a message submitted meanwhile is not covered by it.
      if (atomic) this.update({ held: undefined });
      await this.discard(item.id, atomic);
      this.update({ notices: [...this.state.notices, { id: item.id, text: item.text, deliveredMode: status }] });
    } catch (error) {
      if (conflict(error, 'thread_idle') || conflict(error, 'steer_turn_mismatch')) {
        // Definitive non-admission. Keep the same ID and position, now as a turn.
        try {
          await this.durable.setDelivery(item.id, 'prompt');
          const queue = [...this.state.queue];
          // The original prompt may itself have just been refused as busy.
          const afterParent = queue.findIndex(entry => entry.id === item.steerFor) + 1;
          queue.splice(afterParent, 0, { ...item, steer: false, steerFor: undefined, probeOnBusy: false });
          this.update({ queue });
        } catch (failure) {
          release = this.state.held === 'unconfirmed';
          this.failed(item, failure, true);
        }
      } else if (item.steerFor && error instanceof DaemonError && error.code === 'prompt_pending') {
        // Only a turn-bound steer is safe to repeat unattended. An unbound one could
        // land in a later turn, so it waits for an explicit Retry.
        this.hold(item, 'busy', error.message);
      } else {
        release = this.state.held === 'unconfirmed';
        this.failed(item, error, !transmitting);
      }
    }
    release ||= this.state.held === 'unconfirmed';
    const waiting = this.state.queue.length || this.state.saving.length;
    this.update({ steering: undefined, held: waiting ? this.state.held : undefined });
    // The pause also covers a parent that failed while this follow-up was settling.
    if (release && !waiting && await this.failuresSaved() && this.state.held !== 'unconfirmed') {
      try { await this.durable.resumeThread(this.threadId); }
      catch { /* A restart pauses the thread again, which is safe. */ }
    }
    this.drain();
  }
}
