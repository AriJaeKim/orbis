import type { T3ThreadResponse } from "./generated/v1-threads";

export type T3Message = Pick<T3ThreadResponse["messages"][number], "message_id" | "role" | "content" | "truncated">
  & Partial<Pick<T3ThreadResponse["messages"][number], "attachments" | "image_refs">>;
export interface T3ThreadPage {
  messages: T3Message[];
  /** Pass this to load the page before `messages`. */
  next_before_id: string | null;
}
export type FetchT3Page = (id: string, before: string | null, signal: AbortSignal) => Promise<T3ThreadPage>;

export interface T3ThreadView {
  id: string;
  /** `null` until the first page arrives. */
  page: T3ThreadPage | null;
  loading: boolean;
  failed: boolean;
}

export const T3_THREAD_CACHE_LIMIT = 16;

/** Put a newer read of the tail over the messages already loaded, without hiding a gap. */
export function mergeTail(loaded: T3ThreadPage | undefined, tail: T3ThreadPage): T3ThreadPage {
  const first = tail.messages[0]?.message_id;
  const overlap = loaded && first ? loaded.messages.findIndex((message) => message.message_id === first) : -1;
  // Without an overlap there may be unread messages in between. Keep the tail and its own cursor.
  if (!loaded || overlap < 0) return tail;
  if (overlap === 0) return { messages: tail.messages, next_before_id: loaded.next_before_id };
  return { messages: [...loaded.messages.slice(0, overlap), ...tail.messages], next_before_id: loaded.next_before_id };
}

/**
 * Shows one T3 thread at a time. A thread seen before appears at once and is then refreshed.
 * Selecting another thread cancels the read in progress, and a late answer is ignored.
 * Each open transcript needs its own reader. `recent` only carries pages from one reader to the next:
 * it is copied here and written after a read, so readers never change each other's state.
 */
export class T3ThreadReader {
  private readonly cache: Map<string, T3ThreadPage>;
  private request: AbortController | null = null;
  private selected: string | null = null;

  constructor(
    private readonly fetchPage: FetchT3Page,
    private readonly limit = T3_THREAD_CACHE_LIMIT,
    private readonly recent?: Map<string, T3ThreadPage>,
  ) {
    this.cache = new Map(recent);
  }

  open(id: string, show: (view: T3ThreadView) => void): Promise<void> {
    this.selected = id;
    return this.read(id, null, show, (tail) => mergeTail(this.cache.get(id), tail));
  }

  loadEarlier(id: string, show: (view: T3ThreadView) => void): Promise<void> {
    const loaded = this.cache.get(id);
    const before = loaded?.next_before_id;
    if (this.selected !== id || !loaded || !before) return Promise.resolve();
    return this.read(id, before, show, (older) => {
      if (older.next_before_id === before) throw new Error("The T3 history cursor did not advance.");
      const known = new Set(loaded.messages.map((message) => message.message_id));
      const messages = older.messages.filter((message) => !known.has(message.message_id));
      return { messages: [...messages, ...loaded.messages], next_before_id: older.next_before_id };
    });
  }

  close(): void {
    this.request?.abort();
    this.request = null;
    this.selected = null;
  }

  private async read(
    id: string,
    before: string | null,
    show: (view: T3ThreadView) => void,
    combine: (page: T3ThreadPage) => T3ThreadPage,
  ): Promise<void> {
    this.request?.abort();
    const request = new AbortController();
    this.request = request;
    const current = () => this.request === request;
    show({ id, page: this.cache.get(id) ?? null, loading: true, failed: false });
    try {
      const page = combine(await this.fetchCurrent(id, before, request.signal, current));
      this.remember(id, page);
      show({ id, page, loading: false, failed: false });
    } catch {
      if (current()) show({ id, page: this.cache.get(id) ?? null, loading: false, failed: true });
    } finally {
      if (current()) this.request = null;
    }
  }

  private async fetchCurrent(
    id: string, before: string | null, signal: AbortSignal, current: () => boolean,
  ): Promise<T3ThreadPage> {
    const page = await this.fetchPage(id, before, signal);
    if (!current()) throw new Error("superseded");
    return page;
  }

  private remember(id: string, page: T3ThreadPage): void {
    for (const pages of this.recent ? [this.cache, this.recent] : [this.cache]) {
      pages.delete(id);
      pages.set(id, page);
      if (pages.size > this.limit) {
        const oldest = pages.keys().next().value;
        if (oldest !== undefined) pages.delete(oldest);
      }
    }
  }
}
