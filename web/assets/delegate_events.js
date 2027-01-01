// Live delegate updates from the daemon event stream. The caller passes the
// generated route (V1_ROUTES.getEventsStream) as options.url.
// The stream only says which delegate changed. Callers re-read the canonical
// /v1 lists. When events were lost, onResync re-reads everything, and the resume
// cursor (event_stream_cursor.js) moves on only after that succeeded.
(function (root) {
  "use strict";
  const EVENT_NAME = "delegate_state_changed";
  // Bursts (a batch spawn, a cancel cascade) collapse into one refresh.
  const COALESCE_MS = 250;
  // Every sequenced event moves the cursor, also those nothing here reacts to.
  const CURSOR_ONLY = ["thread_message_delta", "model_catalog_drift",
    "harness_prompt_started", "harness_prompt_finished",
    "blackboard_posted", "ui_theme_changed"];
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

  function parseObject(data) {
    try {
      const value = JSON.parse(data);
      return value && typeof value === "object" ? value : null;
    } catch (_) {
      return null;
    }
  }

  // The inspector and console read the same list. A newer successful publication
  // supersedes older responses, even when a slow sibling request held one up.
  let issued = 0, published = 0;
  function beginListRead() {
    const ticket = ++issued;
    return () => {
      if (ticket <= published) return false;
      published = ticket;
      return true;
    };
  }

  // onChange receives the changed delegates since the last flush, newest state per ID.
  // onGap invalidates outstanding reads before the coalescing delay.
  // onResync re-reads canonical state after a gap and rejects when it could not.
  // onOpenRequests receives the references of all open approvals and secret prompts.
  function connect(options) {
    const EventSource = options.EventSource ?? root.EventSource;
    const setTimer = options.setTimeout ?? root.setTimeout;
    const clearTimer = options.clearTimeout ?? root.clearTimeout;
    const random = options.random ?? Math.random;
    // Full jitter, so many tabs do not reconnect in the same instant.
    const jitter = (cap) => Math.round(random() * cap);
    if (typeof EventSource !== "function" || typeof options.onChange !== "function" || !options.url) return null;
    let source = null, flushTimer = null, retryTimer = null, retryMs = RETRY_MIN_MS, closed = false;
    let pending = new Map();
    const cursor = root.fwEventCursor?.create({ url: options.url, storage: options.storage })
      ?? { accept: () => true, adopt() {}, commit() {}, urlFor: () => options.url };
    let gap = false, resyncing = false, resyncAgain = false;
    let resyncTimer = null, resyncMs = RETRY_MIN_MS;
    const flush = () => {
      flushTimer = null;
      const changes = [...pending.values()];
      pending = new Map();
      if (changes.length) {
        // An event means the lists changed: read them again, never replay an older answer.
        root.fwRequestCoalescer?.invalidate();
        try { options.onChange(changes); } catch (_) {}
      }
      if (!gap) cursor.commit();
    };
    const scheduleFlush = () => {
      if (flushTimer == null) flushTimer = setTimer(flush, COALESCE_MS);
    };
    // True when the event is new. A replay can repeat events the page already has.
    const fresh = (message) => {
      if (closed || !cursor.accept(message.lastEventId)) return false;
      if (message.lastEventId) scheduleFlush();
      return true;
    };
    const onEvent = (message) => {
      if (!fresh(message)) return;
      const change = parse(message.data);
      if (!change) return;
      retryMs = RETRY_MIN_MS;
      pending.set(change.task_id, change);
      scheduleFlush();
    };
    const scheduleResync = (delay) => {
      if (resyncTimer != null) clearTimer(resyncTimer);
      resyncTimer = setTimer(resync, delay);
    };
    async function resync() {
      resyncTimer = null;
      resyncing = true;
      resyncAgain = false;
      let done = true;
      root.fwRequestCoalescer?.invalidate();
      try { await options.onResync?.(); } catch (_) { done = false; }
      resyncing = false;
      if (closed) return;
      if (resyncAgain) return scheduleResync(COALESCE_MS);
      if (!done) {
        scheduleResync(jitter(resyncMs));
        resyncMs = Math.min(resyncMs * 2, RETRY_MAX_MS);
        return;
      }
      gap = false;
      resyncMs = RETRY_MIN_MS;
      if (flushTimer != null) clearTimer(flushTimer);
      flush();
    }
    // A reset arrives as two or three events and needs one resync.
    const onGap = () => {
      gap = true;
      published = ++issued;
      // Retire pre-gap reads immediately, even during the resync debounce.
      try { options.onGap?.(); } catch (_) {}
      if (resyncing) resyncAgain = true;
      else scheduleResync(COALESCE_MS);
    };
    const open = () => {
      retryTimer = null;
      if (closed) return;
      source = root.FW_MULTITAB_SSE_MUX?.connect({
        url: options.url, urlFor: cursor.urlFor, EventSource,
        BroadcastChannel: options.BroadcastChannel, locks: options.locks,
        enabled: options.mux, snapshot: "open_requests", onJoin: onGap,
      }) ?? new EventSource(cursor.urlFor());
      source.addEventListener(EVENT_NAME, onEvent);
      for (const name of CURSOR_ONLY) source.addEventListener(name, fresh);
      const onReading = message => {
        if (!fresh(message)) return;
        const payload = parseObject(message.data);
        if (payload && typeof options.onLocalReading === "function") {
          try { options.onLocalReading(payload); } catch (_) {}
        }
      };
      source.addEventListener("local_reading_updated", onReading);
      source.addEventListener("estop_changed", onReading);
      // An idle keepalive has no ID of its own, so the browser repeats the last one it
      // saw. After a reset that ID is stale. Only a sequenced payload names its cursor.
      source.addEventListener("heartbeat", message => {
        const info = parseObject(message.data);
        if (info?.transport?.cursor && info.transport.cursor === message.lastEventId) fresh(message);
        if (typeof options.onHeartbeat === "function") {
          try { options.onHeartbeat(info); } catch (_) {}
        }
      });
      source.addEventListener("daemon_draining", message => {
        if (!fresh(message)) return;
        try {
          const event = JSON.parse(message.data);
          if (event?.type === "daemon_draining" && Array.isArray(event.peers)) {
            root.fwPairing?.failover?.drain(event.peers);
          }
        } catch (_) {}
      });
      source.addEventListener("stream_reset", () => {
        if (closed) return;
        cursor.adopt(null);
        onGap();
      });
      source.addEventListener("resnapshot_required", message => {
        if (closed) return;
        const info = parseObject(message.data);
        // A lagged reader can still replay what it missed, so its position stays.
        if (info && (info.replay_truncated ?? info.reason !== "subscriber_lagged")) {
          cursor.adopt(info.current_cursor);
        }
        onGap();
      });
      source.addEventListener("lagged", () => { if (!closed) onGap(); });
      source.addEventListener("open_requests", message => {
        const payload = closed ? null : parseObject(message.data);
        if (!Array.isArray(payload?.approvals?.items) || !Array.isArray(payload.secrets?.items)) return;
        try { options.onOpenRequests?.(payload); } catch (_) {}
      });
      source.onopen = () => { retryMs = RETRY_MIN_MS; };
      source.onerror = () => {
        if (!closed) root.fwPairing?.failover?.check();
        // The browser retries transient drops itself. A closed source (auth
        // failure, subscriber cap) needs a new connection, with backoff.
        if (closed || source.readyState !== EventSource.CLOSED) return;
        source.close();
        retryTimer = setTimer(open, jitter(retryMs));
        retryMs = Math.min(retryMs * 2, RETRY_MAX_MS);
      };
    };
    // A tab that wakes or regains the network retries now, not after its backoff.
    let suspended = false;
    const suspend = () => {
      if (!root.FW_MULTITAB_SSE_MUX) return;
      suspended = true;
      if (retryTimer != null) clearTimer(retryTimer);
      retryTimer = null;
      source?.close();
    };
    const wake = (event) => {
      if (suspended && event?.type === "pageshow") {
        suspended = false;
        return open();
      }
      if (closed || retryTimer == null || root.document?.visibilityState === "hidden") return;
      clearTimer(retryTimer);
      open();
    };
    const wakeOn = [[root, "online"], [root, "pageshow"], [root.document, "visibilitychange"]];
    root.addEventListener?.("pagehide", suspend);
    for (const [target, name] of wakeOn) target?.addEventListener?.(name, wake);
    open();
    return {
      close() {
        closed = true;
        root.removeEventListener?.("pagehide", suspend);
        for (const [target, name] of wakeOn) target?.removeEventListener?.(name, wake);
        if (flushTimer != null) clearTimer(flushTimer);
        if (retryTimer != null) clearTimer(retryTimer);
        if (resyncTimer != null) clearTimer(resyncTimer);
        source?.close();
      },
    };
  }

  root.fwDelegateEvents = { connect, parse, beginListRead, EVENT_NAME, COALESCE_MS, RETRY_MIN_MS, RETRY_MAX_MS };
})(globalThis);
