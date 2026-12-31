// One socket per route. All participants register the same named events.
// The lock queue, never a channel message or a timer, decides who may connect.
(function (root) {
  "use strict";

  function connect(options) {
    const Source = options.EventSource ?? root.EventSource;
    const direct = () => new Source(options.urlFor?.() ?? options.url);
    const name = "fw:sse:" + options.url;
    let channel, locks, controller;
    if (options.enabled === false) return direct();
    try {
      const Channel = options.BroadcastChannel === undefined ? root.BroadcastChannel : options.BroadcastChannel;
      locks = options.locks === undefined ? root.navigator?.locks : options.locks;
      if (Channel && locks?.request) {
        controller = new AbortController();
        channel = new Channel(name);
      }
    } catch (_) { /* Storage access can be denied even when the APIs exist. */ }
    if (!channel) return direct();

    const listeners = new Map();
    const id = Math.random().toString(36);
    let socket, release, snapshot, closed = false, joined = false;
    const stream = {
      readyState: 0,
      addEventListener(type, callback) {
        if (!listeners.has(type)) {
          listeners.set(type, new Set());
          if (socket) subscribe(type);
        }
        listeners.get(type).add(callback);
      },
      close() {
        if (closed) return;
        closed = true;
        stream.readyState = Source.CLOSED;
        try { socket?.close(); } catch (_) { /* Continue releasing the lock. */ }
        try {
          if (release) channel.postMessage({ type: "leader_bye" });
        } catch (_) { /* The channel may already be closed. */ }
        try { controller.abort(); } finally { release?.(); }
        try { channel.close(); } catch (_) { /* Already torn down. */ }
      },
    };

    function dispatch(event) {
      if (closed) return;
      if (event.type === "open" || event.type === "error") {
        stream.readyState = event.readyState;
        if (event.type === "open") stream.onopen?.(event);
        else stream.onerror?.(event);
      }
      for (const callback of listeners.get(event.type) ?? []) callback(event);
    }
    function publish(event) {
      if (closed) return;
      if (event.type === options.snapshot) snapshot = event;
      if (release) channel.postMessage(event);
      dispatch(event);
    }
    function subscribe(type) {
      if (type === "open" || type === "error") return;
      socket.addEventListener(type, ({ data, lastEventId }) => publish({ type, data, lastEventId }));
    }
    function start() {
      socket = direct();
      socket.onopen = () => publish({ type: "open", readyState: 1 });
      socket.onerror = () => publish({ type: "error", readyState: socket.readyState });
      for (const type of listeners.keys()) subscribe(type);
    }

    // A late joiner missed the connection's initial snapshot and may have
    // a different saved cursor. Refresh canonical state in that tab only.
    channel.onmessage = ({ data }) => {
      if (closed || !data || typeof data.type !== "string") return;
      if (socket) {
        if (data.type === "hello" && stream.readyState === 1) {
          channel.postMessage({ type: "welcome", to: data.id, snapshot });
        }
      } else if (data.type === "welcome" || data.type === "open") {
        // A hello sent before the leader connects may never get a welcome.
        // The first broadcast open also establishes membership.
        if (data.type === "welcome" && (data.to !== id || joined)) return;
        dispatch({ type: "open", readyState: 1 });
        if (data.snapshot) dispatch(data.snapshot);
        if (!joined) {
          joined = true;
          options.onJoin?.();
        }
      } else if (data.type === "leader_bye") {
        stream.readyState = 0;
      } else if (data.type !== "hello") {
        dispatch(data);
      }
    };
    function fallback() {
      if (closed) return;
      // A failure while opening the source belongs to the client's retry
      // policy. Never retry outside the lock while another tab takes over.
      if (release) {
        publish({ type: "error", readyState: Source.CLOSED });
        stream.close();
        return;
      }
      channel.close();
      start();
    }
    try {
      channel.postMessage({ type: "hello", id });
      locks.request(name, { signal: controller.signal }, () => {
        if (closed) return;
        // Resolve only after the previous socket has been closed.
        const held = new Promise(resolve => { release = resolve; });
        start();
        return held;
      }).catch(fallback);
    } catch (_) { fallback(); }
    return stream;
  }

  root.FW_MULTITAB_SSE_MUX = { connect };
})(globalThis);
