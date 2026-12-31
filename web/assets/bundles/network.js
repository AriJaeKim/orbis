
// An older daemon may not serve boot_requests.js. Hidden panels then load at startup.
window.fwWhenShown ||= (_, run) => run();
if (window.location?.search && new URLSearchParams(window.location.search).getAll("demo").some(v => /^(1|true)$/i.test(v))) {
  document.documentElement.dataset.fwDemoMode = "true";
}
window.fwLivePath = "/v1/live";
window.fwCustomProvidersPath = "/v1/providers/custom";
function fwDemoActive() {
  return document.documentElement?.dataset?.fwDemoMode === "true" || window.FW_DEMO === true;
}
function fwSyntheticSnapshot(data) {
  return data?.demo_mode === true || data?.status?.demo_mode === true || data?.synthetic === true;
}
// Include body reads in the deadline even if a WebView ignores abort.
async function fwTimedRequest(timeoutMs, run) {
  const controller = new AbortController();
  let timer;
  const deadline = new Promise((_, reject) => {
    timer = setTimeout(() => {
      reject(new Error("Request timed out"));
      controller.abort();
    }, timeoutMs);
  });
  try {
    return await Promise.race([run(controller.signal), deadline]);
  } finally {
    if (timer && typeof clearTimeout === "function") clearTimeout(timer);
  }
}

const HTTP_UNAUTHORIZED = 401;
const HTTP_UNAVAILABLE = 503;
const LIVE_READ_DELAYS_MS = [0, 750, 1500];
const LIVE_READ_JITTER_MS = 250;
function fwAbortError(signal) {
  return signal?.reason || new DOMException("Aborted", "AbortError");
}
async function fwRetryRead(read, signal) {
  let res;
  for (const delay of LIVE_READ_DELAYS_MS) {
    if (delay) {
      await new Promise((resolve, reject) => {
        if (signal?.aborted) return reject(fwAbortError(signal));
        const onAbort = () => { clearTimeout(t); reject(fwAbortError(signal)); };
        const t = setTimeout(() => { signal?.removeEventListener?.("abort", onAbort); resolve(); }, delay + Math.floor(Math.random() * LIVE_READ_JITTER_MS));
        signal?.addEventListener?.("abort", onAbort, { once: true });
      });
    }
    if (signal?.aborted) throw fwAbortError(signal);
    if (globalThis.document?.getElementById?.("fwAuthLoginOverlay")) return { ok: false, status: HTTP_UNAUTHORIZED };
    res = await read();
    if (res.status !== HTTP_UNAVAILABLE && res.status !== 0) return res;
    res.body?.cancel().catch(() => {});
  }
  return res;
}
// Share parsed reads only while in flight. Never retain a failed response.
async function fwReadThread(threadId, output = false) {
  const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
  const id = encodeURIComponent(threadId);
  const options = { cache: "no-store", signal: AbortSignal.timeout(4000) };
  return output ? fetch(V1_ROUTES.getThreadOutput + "?id=" + id, options)
    : fetch(V1_ROUTES.getThreads + "/" + id, options);
}

const fwPanelReads = new Map();
const HTTP_NOT_MODIFIED = 304;
// The latest live poll that parsed. An unchanged snapshot answers 304 without a body.
let fwLiveRetained = null;
function fwLiveIdentity(data) {
  const nodes = data?.fleet?.nodes;
  const self = Array.isArray(nodes) ? nodes.find(node => node?.is_self) : null;
  return [self?.id, self?.host_id, self?.host, self?.ip, self?.dns, data?.host_id, data?.daemon_id].join("\0");
}
function fwPanelRead(url) {
  const epoch = globalThis.fwOssOnboarding?.generation ?? 0;
  const origin = globalThis.location?.origin;
  const live = url === globalThis.fwLivePath;
  const previous = fwPanelReads.get(url);
  if (previous && (!live || (previous.epoch === epoch && previous.origin === origin))) return previous;
  const pending = fwTimedRequest(12000, async signal => {
    const cache = url.startsWith("/v1/threads?") || url.startsWith("/v1/delegates?") ? "no-cache" : "no-store";
    const known = live && fwLiveRetained?.epoch === epoch && fwLiveRetained.origin === origin
      && fwLiveRetained.identity === fwLiveIdentity(fwLiveRetained.data) ? fwLiveRetained : null;
    const init = { credentials: "same-origin", cache, signal };
    if (known) init.headers = { "If-None-Match": known.tag };
    const res = await fwRetryRead(() => fetch(url, init), signal);
    const tag = res.headers?.get("ETag");
    if (live && res.status === HTTP_NOT_MODIFIED) {
      if (!known || known !== fwLiveRetained || fwPanelReads.get(url) !== pending
          || epoch !== (globalThis.fwOssOnboarding?.generation ?? 0) || origin !== globalThis.location?.origin
          || known.identity !== fwLiveIdentity(known.data) || tag !== known.tag) {
        if (known === fwLiveRetained) fwLiveRetained = null;
        throw new Error("Unvalidated live response");
      }
      // A weak validator confirms the retained representation, not byte equality.
      return { data: known.data, tag, retained: known, unchanged: true };
    }
    if (!res.ok) throw new Error("HTTP " + res.status);
    const data = await res.json();
    if (url.startsWith(globalThis.fwLivePath) && epoch !== (globalThis.fwOssOnboarding?.generation ?? 0)) {
      throw new Error("Demo mode changed");
    }
    if (live) {
      if (fwPanelReads.get(url) !== pending || origin !== globalThis.location?.origin) {
        throw new Error("Superseded live response");
      }
      fwLiveRetained = tag ? { data, tag, epoch, origin, identity: fwLiveIdentity(data) } : null;
      return { data, tag, retained: fwLiveRetained, unchanged: false };
    }
    return { data, tag };
  }).finally(() => { if (fwPanelReads.get(url) === pending) fwPanelReads.delete(url); });
  if (live) Object.assign(pending, { epoch, origin });
  fwPanelReads.set(url, pending);
  return pending;
}
// After a successful mutation, drop in-flight reads (all, or those under a URL prefix) so later reads never join pre-mutation data.
function fwPanelReadsInvalidate(prefix) {
  for (const url of [...fwPanelReads.keys()]) if (!prefix || url.startsWith(prefix)) fwPanelReads.delete(url);
  if (!prefix || globalThis.fwLivePath?.startsWith(prefix)) fwLiveRetained = null;
  globalThis.fwRequestCoalescer?.invalidate(prefix);
}
// A single in-flight read per mutation epoch. The strip may reuse the latest poll.
let adhocSnapshot;
function fwReadAdhoc(force = false) {
  const epoch = window.__fwAdhocFetchEpoch;
  if (adhocSnapshot && adhocSnapshot.epoch === epoch && (adhocSnapshot.pending || (!force && Date.now() - adhocSnapshot.at < 2900))) {
    return adhocSnapshot.promise;
  }
  const read = { epoch, pending: true, at: Date.now() };
  adhocSnapshot = read;
  read.promise = fwTimedRequest(12000, async signal => {
    const r = await fetch("/v1/adhoc", { credentials: "same-origin", cache: "no-store", signal });
    if (!r.ok) throw Error("HTTP " + r.status);
    const data = await r.json();
    if (!Array.isArray(data?.threads)) throw Error("Invalid Ad-Hoc response");
    read.data = data;
    return data;
  }).finally(() => {
    read.pending = false;
    if (!read.data && adhocSnapshot === read) adhocSnapshot = null;
  });
  return read.promise;
}
function fwAfterPaint(work) {
  window.requestAnimationFrame(() => setTimeout(work, 0));
}
// One resume arrives as several events. Every recovery runs once, after the last of them.
const FW_RECONNECT_DEBOUNCE_MS = 100;
const fwRecoveries = new Set();
let fwReconnectTimer = 0;
let fwReconnectBound = false;
function fwOnReconnect(recover) {
  fwRecoveries.add(recover);
  if (fwReconnectBound) return;
  fwReconnectBound = true;
  const schedule = () => {
    if (document.hidden) return;
    clearTimeout(fwReconnectTimer);
    fwReconnectTimer = setTimeout(() => {
      if (document.hidden) return;
      for (const run of fwRecoveries) {
        // One failed recovery must not stop the others.
        try { run(); } catch (error) { console.error(error); }
      }
    }, FW_RECONNECT_DEBOUNCE_MS);
  };
  window.addEventListener("online", schedule);
  // A first page load also fires pageshow. Only a page restored from the back-forward cache needs recovery.
  window.addEventListener("pageshow", event => { if (event.persisted) schedule(); });
  document.addEventListener("visibilitychange", schedule);
  document.addEventListener("resume", schedule);
}
// Install before startup polls. Only a definite 401 can trigger a single retry.
(function installSessionRefresh() {
  if (typeof window.fetch !== "function" || window.__fwSessionAutoRefreshInstalled) return;
  window.__fwSessionAutoRefreshInstalled = true;
  const AUTH_REFRESH_TIMEOUT_MS = 5000;
  const origFetch = window.fetch.bind(window);
  let refreshPromise = null;
  async function refreshSessionCookie(signal) {
    if (signal?.aborted) throw signal.reason || new DOMException("Aborted", "AbortError");
    if (!refreshPromise) {
      refreshPromise = fwTimedRequest(AUTH_REFRESH_TIMEOUT_MS, signal =>
        origFetch("/", { method: "HEAD", credentials: "same-origin", cache: "no-store", signal })
      ).then(res => res.ok).catch(() => false).finally(() => { refreshPromise = null; });
    }
    if (!signal) return refreshPromise;
    // Cancelling one waiter must not abort the refresh for other requests.
    let abort;
    const cancelled = new Promise((_, reject) => {
      abort = () => reject(signal.reason || new DOMException("Aborted", "AbortError"));
      signal.addEventListener("abort", abort, { once: true });
    });
    try {
      return await Promise.race([refreshPromise, cancelled]);
    } finally {
      signal.removeEventListener("abort", abort);
    }
  }
  window.fetch = async function (input, init) {
    if (fwDemoActive()) {
      const url = new URL(input?.url ?? input, document.baseURI || location.origin);
      const method = (init?.method ?? input?.method ?? "GET").toUpperCase();
      if (method !== "GET" || url.origin !== location.origin || url.pathname !== window.fwLivePath) {
        return new Response(null, { status: 403, statusText: "Read-only demo" });
      }
      return origFetch(window.fwLivePath + "?demo=1", init);
    }
    const res = await origFetch(input, init);
    function notifyProvider(response) {
      if (response.status === 401) {
        const target = new URL(input?.url ?? input, document.baseURI || location.origin);
        if (target.origin === location.origin && target.pathname.startsWith(window.fwCustomProvidersPath.replace(/[^/]+$/, ""))) {
          const banner = document.getElementById?.("fwxProviderUnlock");
          if (banner) banner.hidden = false;
        }
      }
      return response;
    }
    if (res.status !== 401 || document.getElementById?.("fwAuthLoginOverlay")) return notifyProvider(res);
    const url = new URL(input?.url ?? input, document.baseURI || location.origin);
    // A failed login or reset consumes a credential attempt. Never replay it.
    if (url.origin !== location.origin || !/^\/(api|v1)\//.test(url.pathname) || url.pathname.startsWith("/v1/auth/")) return res;
    const signal = init?.signal ?? input?.signal;
    const refreshed = await refreshSessionCookie(signal);
    if (signal?.aborted) throw signal.reason || new DOMException("Aborted", "AbortError");
    if (fwDemoActive()) return res;
    // A Request body can be sent only once.
    const spent = typeof Request === "function" && input instanceof Request && input.bodyUsed;
    const retry = refreshed && !spent ? await origFetch(input, init) : res;
    if (retry.status === 401 && typeof window.__fwCheckAuthGate === "function") window.__fwCheckAuthGate();
    return notifyProvider(retry);
  };
})();
