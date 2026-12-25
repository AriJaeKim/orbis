// Delegate list recovery for the Chats tab.
// Tracks /v1/delegates fetch failures, keeps the last-known list visible as stale,
// exposes a delegate-specific retry action with capped backoff, and clears the
// error banner as soon as a fetch succeeds again.
(function (root, factory) {
  "use strict";
  const api = factory();
  if (typeof module === "object" && module && module.exports) module.exports = api;
  else root.FwChatsDelegateRecovery = api;
})(typeof globalThis !== "undefined" ? globalThis : this, function () {
  "use strict";

  const DELEGATE_LIST_KEY = "delegates";
  const DELEGATE_RETRY_BASE_MS = 2000;
  const DELEGATE_RETRY_MAX_MS = 60000;
  const DELEGATE_RETRY_FACTOR = 2;
  const DELEGATE_BANNER_AFTER_FAILURES = 1;
  const DELEGATE_ERROR_FALLBACK = "Delegate list unavailable";
  const DELEGATE_STALE_SUFFIX = " · showing last known delegates";
  const DELEGATE_RETRY_LABEL = "Retry delegates";
  const DELEGATE_RETRYING_LABEL = "Retrying...";
  const INVALID_LIST_MESSAGE = "Invalid delegate list";
  const STATE_EVENT_SUCCESS = "success";
  const STATE_EVENT_FAILURE = "failure";
  const STATE_EVENT_RECOVERED = "recovered";
  const STATE_EVENT_RETRY = "retry";

  // Same unwrapping as pollChatList in web/index.html for the delegates key.
  function normalizeDelegateItems(data) {
    const items = data?.delegates ?? data?.items ?? data;
    // Each delegate must be a plain object: nulls, primitives and nested arrays ([[]]) are malformed.
    if (!Array.isArray(items) || items.some(item => !item || typeof item !== "object" || Array.isArray(item))) {
      throw new Error(INVALID_LIST_MESSAGE);
    }
    return items;
  }

  function retryDelayMs(failures, baseMs, maxMs) {
    const exponent = Math.max(0, failures - 1);
    return Math.min(maxMs, baseMs * Math.pow(DELEGATE_RETRY_FACTOR, exponent));
  }

  // Raw exception text can echo request URLs with token=... query params, so the banner
  // only ever shows a fixed message plus the HTTP status code when one is known.
  function httpStatus(error) {
    const raw = error && (error.status ?? error.statusCode ?? error.response?.status);
    const n = Number(raw);
    if (Number.isInteger(n) && n >= 100 && n <= 599) return n;
    const m = error && typeof error.message === "string" ? /\bHTTP\s+(\d{3})\b/i.exec(error.message) : null;
    return m ? Number(m[1]) : 0;
  }

  function errorText(error) {
    if (error && error.message === INVALID_LIST_MESSAGE) return INVALID_LIST_MESSAGE;
    const status = httpStatus(error);
    return status ? DELEGATE_ERROR_FALLBACK + " (HTTP " + status + ")" : DELEGATE_ERROR_FALLBACK;
  }

  function createDelegateRecovery(options) {
    const opts = options || {};
    if (typeof opts.fetchDelegates !== "function") throw new TypeError("fetchDelegates is required");
    const now = typeof opts.now === "function" ? opts.now : () => Date.now();
    const setTimer = opts.setTimer || ((fn, ms) => setTimeout(fn, ms));
    const clearTimer = opts.clearTimer || (id => clearTimeout(id));
    const baseMs = opts.retryBaseMs > 0 ? opts.retryBaseMs : DELEGATE_RETRY_BASE_MS;
    const maxMs = opts.retryMaxMs > 0 ? opts.retryMaxMs : DELEGATE_RETRY_MAX_MS;
    const autoRetry = opts.autoRetry !== false;
    const listeners = new Set();
    if (typeof opts.onChange === "function") listeners.add(opts.onChange);

    const state = {
      items: [], loadedOnce: false, failures: 0, lastError: "",
      lastSuccessAt: 0, lastFailureAt: 0, nextRetryAt: 0, inFlight: false
    };
    let timer = null;
    let pending = null;
    let disposed = false;

    function snapshot() {
      return Object.freeze({
        key: DELEGATE_LIST_KEY,
        items: state.items,
        loadedOnce: state.loadedOnce,
        failures: state.failures,
        error: state.lastError,
        hasError: state.failures >= DELEGATE_BANNER_AFTER_FAILURES,
        stale: state.loadedOnce && state.failures > 0,
        retrying: state.inFlight,
        lastSuccessAt: state.lastSuccessAt,
        lastFailureAt: state.lastFailureAt,
        nextRetryAt: state.nextRetryAt
      });
    }

    function emit(event) {
      const snap = snapshot();
      for (const listener of listeners) {
        try { listener(snap, event); } catch (_) { /* a broken listener must not stop recovery */ }
      }
    }

    function cancelTimer() {
      if (timer !== null) clearTimer(timer);
      timer = null;
      state.nextRetryAt = 0;
    }

    function scheduleRetry() {
      cancelTimer();
      if (!autoRetry || disposed) return;
      const delay = retryDelayMs(state.failures, baseMs, maxMs);
      state.nextRetryAt = now() + delay;
      timer = setTimer(() => { timer = null; state.nextRetryAt = 0; void retry(); }, delay);
    }

    function recordSuccess(data) {
      if (disposed) return snapshot();
      let items;
      try { items = normalizeDelegateItems(data); } catch (error) { return recordFailure(error); }
      const wasFailing = state.failures > 0;
      cancelTimer();
      state.items = items;
      state.loadedOnce = true;
      state.failures = 0;
      state.lastError = "";
      state.lastSuccessAt = now();
      emit(wasFailing ? STATE_EVENT_RECOVERED : STATE_EVENT_SUCCESS);
      return snapshot();
    }

    // Failures never discard the last good list: the UI keeps rendering it as stale.
    function recordFailure(error) {
      if (disposed) return snapshot();
      state.failures += 1;
      state.lastError = errorText(error);
      state.lastFailureAt = now();
      scheduleRetry();
      emit(STATE_EVENT_FAILURE);
      return snapshot();
    }

    // Join overlapping retries; a manual retry cancels the pending backoff timer.
    function retry() {
      if (disposed) return Promise.resolve(snapshot());
      if (pending) return pending;
      cancelTimer();
      state.inFlight = true;
      emit(STATE_EVENT_RETRY);
      pending = Promise.resolve()
        .then(() => opts.fetchDelegates())
        .then(data => { state.inFlight = false; return recordSuccess(data); },
          error => { state.inFlight = false; return recordFailure(error); })
        .finally(() => { pending = null; });
      return pending;
    }

    function bannerState() {
      const snap = snapshot();
      if (!snap.hasError) return { visible: false, text: "", actionLabel: DELEGATE_RETRY_LABEL, busy: false, stale: false };
      return {
        visible: true,
        text: snap.error + (snap.stale ? DELEGATE_STALE_SUFFIX : ""),
        actionLabel: snap.retrying ? DELEGATE_RETRYING_LABEL : DELEGATE_RETRY_LABEL,
        busy: snap.retrying,
        stale: snap.stale
      };
    }

    // Bind a banner element ({ banner, message, button }); returns an unbind function.
    function bindBanner(parts) {
      const { banner, message, button } = parts || {};
      if (!banner) return () => {};
      const onClick = () => { void retry(); };
      const render = () => {
        const view = bannerState();
        banner.hidden = !view.visible;
        if (banner.dataset) banner.dataset.stale = view.stale ? "true" : "false";
        if (message) message.textContent = view.text;
        if (button) {
          button.textContent = view.actionLabel;
          button.disabled = view.busy;
        }
      };
      if (button && typeof button.addEventListener === "function") button.addEventListener("click", onClick);
      listeners.add(render);
      render();
      return () => {
        listeners.delete(render);
        if (button && typeof button.removeEventListener === "function") button.removeEventListener("click", onClick);
      };
    }

    function subscribe(listener) {
      if (typeof listener !== "function") return () => {};
      listeners.add(listener);
      return () => listeners.delete(listener);
    }

    function dispose() {
      disposed = true;
      cancelTimer();
      listeners.clear();
    }

    return {
      key: DELEGATE_LIST_KEY,
      recordSuccess, recordFailure, retry, bannerState, bindBanner, subscribe, dispose,
      getState: snapshot,
      getItems: () => state.items
    };
  }

  // Counts the server could not read stay "unknown". They are never shown as 0.
  function outageText(view) {
    if (!view || typeof view !== "object") return "";
    const count = value => Number.isInteger(value) && value >= 0 ? String(value) : "unknown";
    const used = " · retries used: " + count(view.attempts_used) + " of " + count(view.max_attempts);
    const next = Number.isFinite(view.next_attempt_at_ms) ? new Date(view.next_attempt_at_ms).toLocaleTimeString() : "unknown";
    if (view.state === "waiting") return "Provider outage: waiting to retry at " + next + used;
    if (view.state === "retrying") return "Provider outage: retrying now" + used;
    if (view.state === "parked") return "Provider outage: automatic retries stopped" + used;
    return "Provider outage: status unknown" + used;
  }

  return {
    outageText,
    DELEGATE_LIST_KEY,
    DELEGATE_RETRY_BASE_MS,
    DELEGATE_RETRY_MAX_MS,
    DELEGATE_RETRY_FACTOR,
    DELEGATE_BANNER_AFTER_FAILURES,
    DELEGATE_RETRY_LABEL,
    DELEGATE_RETRYING_LABEL,
    DELEGATE_STALE_SUFFIX,
    STATE_EVENT_SUCCESS,
    STATE_EVENT_FAILURE,
    STATE_EVENT_RECOVERED,
    STATE_EVENT_RETRY,
    normalizeDelegateItems,
    errorText,
    retryDelayMs,
    createDelegateRecovery
  };
});
