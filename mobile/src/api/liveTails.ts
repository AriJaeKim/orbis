import type { ThreadPage } from './contracts';

export const MAX_LIVE_TAIL_MESSAGES = 16;
// UTF-16 storage, two bytes per code unit.
export const MAX_LIVE_TAIL_MESSAGE_BYTES = 256 * 1024;
export const MAX_LIVE_TAIL_BYTES = 1024 * 1024;
// Bounds the notes kept about messages that have left the buffer.
const MAX_MESSAGE_NOTES = 64;
const UTF16_UNIT_BYTES = 2;

// `replayed` collects chunks while they may still repeat text that `text` already holds.
type Tail = { text: string; replayed?: string };
type Streaming = { fetchedAt: number; texts: Map<string, Tail> };

const size = (text: string) => text.length * UTF16_UNIT_BYTES;
const key = (thread: string, id: string) => JSON.stringify([thread, id]);

function note<T>(notes: Map<string, T>, at: string, value: T) {
  notes.delete(at);
  notes.set(at, value);
  if (notes.size > MAX_MESSAGE_NOTES) notes.delete(notes.keys().next().value!);
}

/** `base` followed by the part of `chunks` past the longest suffix of `base` that starts them. */
function joined(base: string, chunks: string) {
  let shared = Math.min(base.length, chunks.length);
  while (shared && !base.endsWith(chunks.slice(0, shared))) shared--;
  return base + chunks.slice(shared);
}

/** Streamed message text the SQLite cache does not hold yet, kept in memory per thread. */
export function liveTails() {
  const threads = new Map<string, Streaming>();
  // True: the daemon's page ran ahead of the stream, so the next chunks may repeat it.
  const ahead = new Map<string, boolean>();
  // Messages too large to buffer, or left over from a finished turn: time of the last page read.
  const paged = new Map<string, number>();
  let resumed = false;

  // A page holds the buffered text once it is at least as long. A shorter one is stale.
  const inPage = (page: ThreadPage, id: string, text: string) => page.messages.some(message =>
    message.id === id && message.content !== '' && message.content.length >= text.length);
  const unsaved = (thread: string, page: ThreadPage, finished?: string) =>
    [...threads.get(thread)?.texts ?? []]
      .filter(([id, tail]) => id !== finished && !inPage(page, id, tail.text)).map(([id]) => id);

  /** False when holding this tail for the message would pass a limit. */
  function fits(thread: string, id: string, { text, replayed = '' }: Tail) {
    let count = 1;
    let bytes = size(text) + size(replayed);
    if (bytes > MAX_LIVE_TAIL_MESSAGE_BYTES) return false;
    for (const [name, { texts }] of threads) for (const [other, tail] of texts) {
      if (name === thread && other === id) continue;
      count++;
      bytes += size(tail.text) + size(tail.replayed ?? '');
    }
    return count <= MAX_LIVE_TAIL_MESSAGES && bytes <= MAX_LIVE_TAIL_BYTES;
  }

  function remove(thread: string, id: string) {
    const entry = threads.get(thread);
    entry?.texts.delete(id);
    if (entry && !entry.texts.size) threads.delete(thread);
  }

  return {
    get empty() { return !threads.size; },
    has: (thread: string) => threads.has(thread),
    text: (thread: string, id: string) => threads.get(thread)?.texts.get(id)?.text,
    /** The connection resumed from a cursor, so chunks the daemon's page holds may arrive again. */
    resume() { resumed = true; },
    /** Undefined unless the message is read from the daemon instead. Then, its last read time. */
    pagedAt: (thread: string, id: string) => paged.get(key(thread, id)),
    paged(thread: string, id: string) { note(paged, key(thread, id), Date.now()); },
    /** `saved` is the cached text, used when nothing is buffered. False when over a limit. */
    append(thread: string, id: string, chunk: string, saved: string) {
      const at = key(thread, id);
      const held: Tail = threads.get(thread)?.texts.get(id)
        ?? { text: saved, replayed: saved && (ahead.get(at) ?? resumed) ? '' : undefined };
      ahead.delete(at);
      let { text, replayed } = held;
      if (replayed === undefined) text += chunk;
      else {
        replayed += chunk;
        if (!text.includes(replayed)) {
          text = joined(text, replayed);
          replayed = undefined;
        }
      }
      if (!fits(thread, id, { text, replayed })) {
        remove(thread, id);
        note(paged, at, 0);
        return false;
      }
      let entry = threads.get(thread);
      if (!entry) threads.set(thread, entry = { fetchedAt: Date.now(), texts: new Map() });
      entry.texts.set(id, { text, replayed });
      return true;
    },
    /** True when the daemon's tail has not been read for this long. */
    due(thread: string, ms: number) {
      const entry = threads.get(thread);
      return !!entry && Date.now() - entry.fetchedAt >= ms;
    },
    /** True when saving these pages leaves no text that exists only in memory. */
    drainedBy(pages: ReadonlyMap<string, ThreadPage>, finished?: string, turnOver = false) {
      return [...threads.keys()].every(thread => {
        const page = pages.get(thread);
        return !!page && (turnOver || !unsaved(thread, page, finished).length);
      });
    },
    /**
     * Call after the pages are saved. `finished` names a message the stream has closed.
     * `turnOver` also discards text a finished turn never saved.
     */
    settle(pages: ReadonlyMap<string, ThreadPage>, finished?: string, turnOver = false) {
      for (const [thread, page] of pages) {
        if (finished !== undefined) {
          ahead.delete(key(thread, finished));
          paged.delete(key(thread, finished));
        }
        const entry = threads.get(thread);
        if (!entry) continue;
        const keep = new Set(unsaved(thread, page, finished));
        for (const [id, tail] of entry.texts) {
          if (id !== finished && keep.has(id)) {
            if (!turnOver) continue;
            // Later chunks have nothing safe to extend, so they are read from the daemon.
            note(paged, key(thread, id), 0);
          } else if (id !== finished) {
            const saved = page.messages.find(message => message.id === id)!.content;
            note(ahead, key(thread, id), tail.replayed !== undefined || saved.length > tail.text.length);
          }
          entry.texts.delete(id);
        }
        entry.fetchedAt = Date.now();
        if (!entry.texts.size) threads.delete(thread);
      }
    },
    overlay(thread: string, page: ThreadPage): ThreadPage {
      const texts = threads.get(thread)?.texts;
      if (!texts) return page;
      const added = new Map(texts);
      const messages = page.messages.map(message => {
        const tail = added.get(message.id);
        added.delete(message.id);
        return !tail || message.content.length >= tail.text.length ? message : { ...message, content: tail.text };
      });
      for (const [id, { text }] of added) messages.push({ id, role: 'assistant', content: text });
      return { ...page, messages };
    },
    retain(listed: ReadonlySet<string>) {
      for (const thread of threads.keys()) if (!listed.has(thread)) threads.delete(thread);
    },
    drop: (thread: string) => { threads.delete(thread); },
    clear() {
      threads.clear();
      ahead.clear();
      paged.clear();
      resumed = false;
    },
  };
}
