import type { ThreadPage } from './contracts';

type Streaming = { fetchedAt: number; texts: Map<string, string> };

// The message has its full text, or newer text, in the daemon's page.
const inPage = (page: ThreadPage, id: string) => page.messages.some(message => message.id === id && message.content !== '');

/** Streamed message text the SQLite cache does not hold yet, kept in memory per thread. */
export function liveTails() {
  const threads = new Map<string, Streaming>();
  const unsaved = (thread: string, page: ThreadPage, finished?: string) =>
    [...threads.get(thread)?.texts.keys() ?? []].filter(id => id !== finished && !inPage(page, id));

  return {
    get empty() { return !threads.size; },
    has: (thread: string) => threads.has(thread),
    text: (thread: string, id: string) => threads.get(thread)?.texts.get(id),
    append(thread: string, id: string, text: string) {
      let entry = threads.get(thread);
      if (!entry) threads.set(thread, entry = { fetchedAt: Date.now(), texts: new Map() });
      entry.texts.set(id, text);
    },
    /** True when the daemon's tail has not been read for this long. */
    due(thread: string, ms: number) {
      const entry = threads.get(thread);
      return !!entry && Date.now() - entry.fetchedAt >= ms;
    },
    /** True when saving these pages leaves no text that exists only in memory. */
    drainedBy(pages: ReadonlyMap<string, ThreadPage>, finished?: string) {
      return [...threads.keys()].every(thread => {
        const page = pages.get(thread);
        return !!page && !unsaved(thread, page, finished).length;
      });
    },
    /** Call after the pages are saved. `finished` names a message the stream has closed. */
    settle(pages: ReadonlyMap<string, ThreadPage>, finished?: string) {
      for (const [thread, page] of pages) {
        const entry = threads.get(thread);
        if (!entry) continue;
        const keep = new Set(unsaved(thread, page, finished));
        for (const id of entry.texts.keys()) if (!keep.has(id)) entry.texts.delete(id);
        entry.fetchedAt = Date.now();
        if (!entry.texts.size) threads.delete(thread);
      }
    },
    overlay(thread: string, page: ThreadPage): ThreadPage {
      const texts = threads.get(thread)?.texts;
      if (!texts) return page;
      const added = new Map(texts);
      const messages = page.messages.map(message => {
        const content = added.get(message.id);
        added.delete(message.id);
        return content === undefined ? message : { ...message, content };
      });
      for (const [id, content] of added) messages.push({ id, role: 'assistant', content });
      return { ...page, messages };
    },
    retain(listed: ReadonlySet<string>) {
      for (const thread of threads.keys()) if (!listed.has(thread)) threads.delete(thread);
    },
    drop: (thread: string) => { threads.delete(thread); },
    clear: () => threads.clear(),
  };
}
