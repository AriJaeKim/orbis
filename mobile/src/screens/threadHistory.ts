import { InvalidDaemonResponse, type ThreadPage } from '../api/contracts';
import { DaemonError, type DaemonClient } from '../api/daemonClient';

export const THREAD_POLL_MS = 15_000;

// The tail can slide forward while a reader is looking at an older page.
// Only join pages at a known boundary. A clear or a gap needs a new cursor.
function refreshTail(current: ThreadPage | undefined, tail: ThreadPage): ThreadPage {
  if (!current) return tail;
  const boundary = tail.olderCursor
    ? current.messages.findIndex(message => message.id === tail.messages[0].id) : 0;
  // An unchanged poll should not remount previews or rescan Markdown across older pages.
  if (boundary >= 0 && (boundary > 0 || current.olderCursor === tail.olderCursor)
      && current.messages.length === boundary + tail.messages.length
      && tail.messages.every((message, i) => {
        const saved = current.messages[boundary + i];
        return saved.id === message.id && saved.content === message.content && saved.role === message.role
          && JSON.stringify(saved.metadata) === JSON.stringify(message.metadata);
      })) return current;
  if (boundary <= 0) return tail;
  return {
    messages: [...current.messages.slice(0, boundary), ...tail.messages],
    olderCursor: current.olderCursor,
  };
}

function prepend(current: ThreadPage, older: ThreadPage): ThreadPage {
  if (older.olderCursor === current.olderCursor) throw new InvalidDaemonResponse();
  const seen = new Set(current.messages.map(message => message.id));
  const prefix = older.messages.filter(message => !seen.has(message.id));
  if (!prefix.length && older.olderCursor) throw new InvalidDaemonResponse();
  return { messages: [...prefix, ...current.messages], olderCursor: older.olderCursor };
}

type Reading = { page?: ThreadPage; busy: boolean; error: string };

export class ThreadHistory {
  readonly anchor = new MessageAnchor();
  private value: Reading;
  private listeners = new Set<() => void>();
  private running?: AbortController;
  private timer?: ReturnType<typeof setTimeout>;
  private active = false;
  /** Counts synced tails, so a read that began before one can tell. */
  private revision = 0;

  constructor(private readonly read: DaemonClient['fetchThreadPage'], private readonly id: string,
    cached?: ThreadPage | null) {
    this.value = { page: cached ?? undefined, busy: true, error: '' };
  }

  /** Merge a tail committed by the background sync, without a request of its own. */
  receive(tail: ThreadPage | null | undefined) {
    if (!tail || (tail.olderCursor && !tail.messages.length)) return;
    const page = refreshTail(this.value.page, tail);
    if (page === this.value.page) return;
    this.revision++;
    this.publish({ ...this.value, page });
  }

  snapshot = () => this.value;
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };

  private publish(value: Reading) {
    this.value = value;
    for (const listener of this.listeners) listener();
  }

  start() {
    this.active = true;
    return this.refresh();
  }

  pause() {
    this.active = false;
    this.anchor.cancel();
    clearTimeout(this.timer);
    this.running?.abort();
    this.running = undefined;
  }

  refresh = () => this.load('refresh');
  older = () => this.load('older');

  private async load(kind: 'older' | 'refresh' | 'poll') {
    const current = this.value.page;
    const cursor = kind === 'older' ? current?.olderCursor : undefined;
    if (!this.active || (kind === 'older' && !cursor)) return;
    // User actions can preempt a silent poll, but never race another page turn.
    if (this.running && this.value.busy) return;
    clearTimeout(this.timer);
    this.running?.abort();
    const controller = this.running = new AbortController();
    const { revision } = this;
    if (kind !== 'poll') this.publish({ ...this.value, busy: true });
    try {
      const result = await this.read(this.id, cursor ?? undefined, controller.signal);
      if (controller.signal.aborted) return;
      // A synced tail can arrive during the request. Never overwrite it with an older copy.
      const latest = this.value.page;
      const page = cursor && latest ? (latest.olderCursor === cursor ? prepend(latest, result) : latest)
        : revision === this.revision ? refreshTail(latest, result) : latest;
      if (kind === 'poll' && page === latest && !this.value.error) return;
      if (cursor && latest && page && page.messages.length > latest.messages.length) this.anchor.capture();
      this.publish({ page, busy: false, error: '' });
    } catch (error) {
      if (controller.signal.aborted) return;
      const expired = cursor && error instanceof DaemonError && error.status === 409;
      this.publish({
        page: expired ? undefined : this.value.page, busy: false,
        error: expired ? 'Conversation changed. Pull to refresh.'
          : error instanceof Error ? error.message : 'Could not load messages.',
      });
    } finally {
      if (this.running === controller) {
        this.running = undefined;
        this.timer = setTimeout(() => void this.load('poll'), THREAD_POLL_MS);
      }
    }
  }
}

// Cards are nested inside the Conversation card, so the ScrollView's native
// maintainVisibleContentPosition cannot anchor an individual message.
export class MessageAnchor {
  private first?: { id: string; y: number };
  private pending?: { id: string; y: number };

  capture() { this.pending = this.first; }
  cancel() { this.pending = undefined; }

  layout(id: string, first: boolean, y: number) {
    if (first) this.first = { id, y };
    if (this.pending?.id !== id) return 0;
    const delta = y - this.pending.y;
    this.cancel();
    return delta;
  }
}
