// Live delegate updates from the daemon event stream. The caller passes the
// generated route (V1_ROUTES.getEventsStream) as options.url.
// The stream only says which delegate changed. Callers re-read the canonical
// /v1 lists, so a missed event costs one poll interval and nothing else.
(function (root) {
  "use strict";
  const EVENT_NAME = "delegate_state_changed";
  // Bursts (a batch spawn, a cancel cascade) collapse into one refresh.
  const COALESCE_MS = 250;
  const RETRY_MIN_MS = 5000;
  const RETRY_MAX_MS = 60000;

  function parse(data) {
    try {
      const event = JSON.parse(data);
      const id = typeof event?.task_id === "string" ? event.task_id : "";
      if (!id) return null;
      const change = { task_id: id, state: typeof event.state === "string" ? event.state : "unknown" };
      for (const key of ["parent_thread_id", "thread_id"]) {
        if (typeof event[key] === "string" && event[key].trim()) change[key] = event[key].trim();
      }
      return change;
    } catch (_) {
      return null;
    }
  }

  // onChange receives the changed delegates since the last flush, newest state per ID.
  function connect(options) {
    const EventSource = options.EventSource ?? root.EventSource;
    const setTimer = options.setTimeout ?? root.setTimeout;
    const clearTimer = options.clearTimeout ?? root.clearTimeout;
    if (typeof EventSource !== "function" || typeof options.onChange !== "function" || !options.url) return null;
    let source = null, flushTimer = null, retryTimer = null, retryMs = RETRY_MIN_MS, closed = false;
    let pending = new Map();
    const flush = () => {
      flushTimer = null;
      const changes = [...pending.values()];
      pending = new Map();
      if (changes.length) {
        try { options.onChange(changes); } catch (_) {}
      }
    };
    const onEvent = (message) => {
      const change = parse(message.data);
      if (!change) return;
      retryMs = RETRY_MIN_MS;
      pending.set(change.task_id, change);
      if (flushTimer == null) flushTimer = setTimer(flush, COALESCE_MS);
    };
    const open = () => {
      retryTimer = null;
      if (closed) return;
      source = new EventSource(options.url);
      source.addEventListener(EVENT_NAME, onEvent);
      source.addEventListener("daemon_draining", message => {
        if (closed) return;
        try {
          const event = JSON.parse(message.data);
          if (event?.type === "daemon_draining" && Array.isArray(event.peers)) {
            root.fwPairing?.failover?.drain(event.peers);
          }
        } catch (_) {}
      });
      source.onopen = () => { retryMs = RETRY_MIN_MS; };
      source.onerror = () => {
        if (!closed) root.fwPairing?.failover?.check();
        // The browser retries transient drops itself. A closed source (auth
        // failure, subscriber cap) needs a new connection, with backoff.
        if (closed || source.readyState !== EventSource.CLOSED) return;
        source.close();
        retryTimer = setTimer(open, retryMs);
        retryMs = Math.min(retryMs * 2, RETRY_MAX_MS);
      };
    };
    open();
    return {
      close() {
        closed = true;
        if (flushTimer != null) clearTimer(flushTimer);
        if (retryTimer != null) clearTimer(retryTimer);
        source?.close();
      },
    };
  }

  root.fwDelegateEvents = { connect, parse, EVENT_NAME, COALESCE_MS, RETRY_MIN_MS, RETRY_MAX_MS };
})(globalThis);
