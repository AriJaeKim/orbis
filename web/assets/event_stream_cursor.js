// Resume cursor for the daemon event stream. A page that reopens the stream asks for
// the events after the last one it handled, so a reload or a daemon hiccup loses nothing.
// Event IDs are "<epoch>-<seq>". The epoch changes when the daemon restarts.
(function (root) {
  "use strict";
  const STORAGE_KEY = "orbis.events.cursor.v1";
  const EVENT_ID = /^([0-9A-Za-z]+)-(\d{1,20})$/;

  // Sequence numbers are 64-bit, so they are compared as BigInt.
  function parse(raw) {
    const match = typeof raw === "string" ? EVENT_ID.exec(raw) : null;
    return match && { id: raw, epoch: match[1], seq: BigInt(match[2]) };
  }

  // sessionStorage is per tab, so tabs never move each other's cursor. Reading the
  // property itself throws when storage is blocked. The cursor then lives in memory.
  function tabStorage() {
    try { return root.sessionStorage; } catch (_) { return null; }
  }

  function create({ url, storage = tabStorage() }) {
    let saved = null;
    try { saved = parse(storage?.getItem(STORAGE_KEY)); } catch (_) {}
    // `seen` stops duplicates. `committed` is what the page has finished handling.
    let seen = saved, committed = saved;
    return {
      // False for an event this page already has. An event without an ID is always new.
      accept(raw) {
        const next = parse(raw);
        if (!next) return true;
        if (seen && seen.epoch === next.epoch && next.seq <= seen.seq) return false;
        seen = next;
        return true;
      },
      // Move past events that cannot be replayed. The caller resyncs before it commits.
      adopt(raw) { seen = parse(raw); },
      commit() {
        if (committed?.id === seen?.id) return;
        committed = seen;
        try {
          if (committed) storage?.setItem(STORAGE_KEY, committed.id);
          else storage?.removeItem(STORAGE_KEY);
        } catch (_) {}
      },
      urlFor() {
        return committed ? url + (url.includes("?") ? "&" : "?") + "since=" + committed.id : url;
      },
    };
  }

  root.fwEventCursor = { create, parse, STORAGE_KEY };
})(globalThis);
