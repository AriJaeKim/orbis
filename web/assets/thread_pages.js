// Message tails for the slim /v1/threads list. List rows carry metadata only, so
// the feed, finished cards and phone bubbles read a small page of each recently
// changed thread here instead of downloading every transcript on each poll.
(function (root) {
  "use strict";
  // Threads followed for new replies. Older ones load when they are opened.
  const FOLLOW_ROWS = 12;
  const PARALLEL_READS = 4;
  const TAIL_BYTES = 32 * 1024;
  const CACHED_TAILS = 64;
  const tails = new Map();
  // Arrays this module attached. They may be replaced; any other messages belong to the caller.
  const attached = new WeakSet();
  let running = null;

  const idOf = row => String(row?.thread_id || row?.id || "");
  const versionOf = row => String(row.updated_at || "") + "#" + (row.message_count ?? "");
  const hasOwn = row => Array.isArray(row.messages) && !attached.has(row.messages);
  const isNative = row => idOf(row) && !hasOwn(row) && !row.parent_thread_id && !row.delegate_id
    && !row.ad_hoc && !row.archived && !idOf(row).startsWith("t3:") && String(row.source || "").toLowerCase() !== "t3";

  function remember(id, version, messages) {
    tails.delete(id);
    attached.add(messages);
    tails.set(id, { version, messages });
    while (tails.size > CACHED_TAILS) tails.delete(tails.keys().next().value);
  }

  // Rows that already carry messages (an older daemon, a local edit) are kept as they are.
  function attach(rows) {
    return rows.map(row => {
      const tail = row && !hasOwn(row) && tails.get(idOf(row));
      return tail ? { ...row, messages: tail.messages } : row;
    });
  }

  function stale(rows) {
    return rows.filter(isNative)
      .sort((a, b) => String(b.updated_at || "").localeCompare(String(a.updated_at || "")))
      .slice(0, FOLLOW_ROWS)
      .filter(row => tails.get(idOf(row))?.version !== versionOf(row));
  }

  async function readTail(row, read) {
    const id = idOf(row);
    if (row.message_count === 0) { remember(id, versionOf(row), []); return true; }
    const path = "/" + encodeURIComponent(id);
    let data;
    try {
      data = await read(path + "?max_bytes=" + TAIL_BYTES + "&subthreads_limit=1");
    } catch (error) {
      // One message can exceed the page. Its preview is enough for a card.
      if (!/\b413\b/.test(String(error?.message))) throw error;
      data = await read(path + "?preview=1");
    }
    const messages = data?.messages ?? data?.thread?.messages;
    if (!Array.isArray(messages)) return false;
    remember(id, versionOf(row), messages);
    return true;
  }

  // Resolves to true when at least one tail changed. A failed read keeps the last
  // known tail and is retried by the next poll.
  function hydrate(rows, read) {
    if (running) return running;
    const queue = stale(rows);
    if (!queue.length) return Promise.resolve(false);
    let changed = false;
    const worker = async () => {
      for (let row = queue.shift(); row; row = queue.shift()) {
        try { changed = await readTail(row, read) || changed; } catch { /* retried by the next poll */ }
      }
    };
    running = Promise.all(Array.from({ length: PARALLEL_READS }, worker))
      .then(() => changed).finally(() => { running = null; });
    return running;
  }

  root.fwThreadPages = { attach, hydrate, FOLLOW_ROWS };
})(globalThis);
