// Visibility gate for the Monitor tab's background T3 polling.
// Decides each tick from page visibility, the visible list/status surfaces and
// registered consumers, so hidden tabs stop polling while the active chat keeps
// refreshing whenever the page itself is visible.
(function (root, factory) {
  "use strict";
  const api = factory();
  if (typeof module === "object" && module && module.exports) module.exports = api;
  else root.FwMonitorVisibilityGate = api;
})(typeof globalThis !== "undefined" ? globalThis : this, function () {
  "use strict";

  const MONITOR_PERIOD_MS = 15000;
  const LIST_REFRESH_FILTERS = Object.freeze(["all", "t3"]);
  const LIST_TOP_SCROLL = 0;
  const VISIBILITY_EVENT = "visibilitychange";
  const REASON_HIDDEN = "hidden";
  const REASON_ACTIVE_CHAT = "active-chat";
  const REASON_STATUS_VISIBLE = "status-visible";
  const REASON_CONSUMER = "consumer";
  const REASON_IDLE = "idle";
  const CONSUMER_CONSOLE = "console";
  const CONSUMER_RUNNING = "running";

  // Pure tick decision, mirroring the fwVisibleInterval body in web/index.html.
  function decideMonitorTick(ctx) {
    const c = ctx || {};
    const decision = { loadList: false, refreshActiveChat: false, monitor: false, reason: REASON_IDLE };
    if (c.hidden) {
      decision.reason = REASON_HIDDEN;
      return decision;
    }
    const search = typeof c.searchText === "string" ? c.searchText.trim() : "";
    decision.loadList = LIST_REFRESH_FILTERS.includes(c.activeFilter) && !!c.listVisible &&
      (Number(c.listScrollTop) || LIST_TOP_SCROLL) === LIST_TOP_SCROLL && !search;
    if (c.activeChat) {
      decision.refreshActiveChat = true;
      decision.monitor = true;
      decision.reason = REASON_ACTIVE_CHAT;
    } else if (c.statusVisible) {
      decision.monitor = true;
      decision.reason = REASON_STATUS_VISIBLE;
    } else if (Number(c.consumers) > 0) {
      decision.monitor = true;
      decision.reason = REASON_CONSUMER;
    }
    return decision;
  }

  function createMonitorVisibilityGate(options) {
    const opts = options || {};
    const doc = opts.document || (typeof document !== "undefined" ? document : null);
    const getContext = typeof opts.getContext === "function" ? opts.getContext : () => ({});
    const actions = opts.actions || {};
    const period = opts.periodMs > 0 ? opts.periodMs : MONITOR_PERIOD_MS;
    const startInterval = opts.setInterval || ((fn, ms) => setInterval(fn, ms));
    const stopInterval = opts.clearInterval || (id => clearInterval(id));
    const consumers = new Map();
    const holds = new Map(); // name -> outstanding acquire() count
    const stats = { ticks: 0, skippedHidden: 0, listLoads: 0, chatRefreshes: 0, monitors: 0 };
    let timer = null;
    let started = false;
    let lastDecision = null;

    const isHidden = () => !!(doc && doc.hidden);

    function consumerCount() {
      let count = 0;
      const names = new Set([...consumers.keys(), ...holds.keys()]);
      for (const name of names) if (consumers.get(name) || holds.get(name) > 0) count += 1;
      return count;
    }

    function call(name, arg) {
      const fn = actions[name];
      if (typeof fn !== "function") return;
      try {
        const result = fn(arg);
        if (result && typeof result.catch === "function") result.catch(() => {});
      } catch (_) { /* one failing surface must not stop the others */ }
    }

    function tick() {
      stats.ticks += 1;
      const ctx = Object.assign({}, getContext() || {});
      ctx.hidden = isHidden();
      ctx.consumers = consumerCount();
      const decision = decideMonitorTick(ctx);
      lastDecision = decision;
      if (decision.reason === REASON_HIDDEN) {
        stats.skippedHidden += 1;
        return decision;
      }
      if (decision.loadList) { stats.listLoads += 1; call("loadList"); }
      if (decision.refreshActiveChat) { stats.chatRefreshes += 1; call("refreshActiveChat", ctx.activeChat); }
      if (decision.monitor) { stats.monitors += 1; call("monitor"); }
      return decision;
    }

    function arm() {
      if (timer !== null || isHidden()) return;
      timer = startInterval(tick, period);
    }

    function disarm() {
      if (timer !== null) stopInterval(timer);
      timer = null;
    }

    // Hidden: stop the timer outright. Visible again: catch up once, then resume.
    function onVisibility() {
      if (!started) return;
      if (isHidden()) { disarm(); return; }
      if (timer === null) { tick(); arm(); }
    }

    function start() {
      if (started) return api;
      started = true;
      if (doc && typeof doc.addEventListener === "function") doc.addEventListener(VISIBILITY_EVENT, onVisibility);
      arm();
      return api;
    }

    function stop() {
      if (!started) return api;
      started = false;
      disarm();
      if (doc && typeof doc.removeEventListener === "function") doc.removeEventListener(VISIBILITY_EVENT, onVisibility);
      return api;
    }

    // A consumer (console feed, running pill, Orbit node) keeps monitoring alive while enabled.
    function setConsumer(name, active) {
      consumers.set(String(name), !!active);
    }

    // Reference-counted: each acquire returns its own one-shot release, so two holders of the
    // same name keep monitoring alive until both have released.
    function acquire(name) {
      const key = String(name);
      holds.set(key, (holds.get(key) || 0) + 1);
      let released = false;
      return () => {
        if (released) return;
        released = true;
        const left = (holds.get(key) || 0) - 1;
        if (left > 0) holds.set(key, left); else holds.delete(key);
      };
    }

    const api = {
      start, stop, tick, setConsumer, acquire,
      isRunning: () => timer !== null,
      consumerCount,
      lastDecision: () => lastDecision,
      stats: () => Object.assign({}, stats)
    };
    return api;
  }

  return {
    MONITOR_PERIOD_MS,
    LIST_REFRESH_FILTERS,
    VISIBILITY_EVENT,
    REASON_HIDDEN,
    REASON_ACTIVE_CHAT,
    REASON_STATUS_VISIBLE,
    REASON_CONSUMER,
    REASON_IDLE,
    CONSUMER_CONSOLE,
    CONSUMER_RUNNING,
    decideMonitorTick,
    watchPanel(host, refresh, period) {
      let timer;
      const sync = () => {
        if (!host.classList.contains("is-active")) {
          if (timer) fwStopInterval(timer);
          timer = null;
        } else if (!timer) {
          timer = fwVisibleInterval(refresh, period);
          if (!document.hidden) refresh();
        }
      };
      const options = { attributes: true, attributeFilter: ["class"] };
      let stop = globalThis.FWOperatorPanel?.observe?.(host, options, sync);
      if (!stop && typeof MutationObserver === "function") {
        const observer = new MutationObserver(sync);
        observer.observe(host, options);
        stop = () => observer.disconnect();
      }
      sync();
      return () => {
        stop?.();
        if (timer) fwStopInterval(timer);
      };
    },
    createMonitorVisibilityGate
  };
});
