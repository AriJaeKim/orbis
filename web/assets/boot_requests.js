// Fewer repeated reads while the dashboard boots or resumes.
// Loaded in <head> before anything fetches. Without it, every caller still
// works and simply sends its own request.
(function (root) {
  "use strict";
  // Panels ask for these within milliseconds of each other. Other URLs, custom
  // headers and explicit reloads always go straight to the daemon. So does every
  // read sent before the generated routes have loaded.
  const SHARED_PATHS = new Set();
  function shareRoutes(routes) {
    for (const path of [
      routes.getToggles, routes.getLive, routes.getSchedules, routes.getHealth, routes.getStatus, routes.getAuthStatus,
      routes.getLoopsCatalog, routes.getProjects, routes.getProviders, routes.getProviders + "/custom", routes.getProvidersAuth,
      routes.getIntegrationsT3, routes.getDoctor, routes.getThreads, routes.getDelegates,
    ]) SHARED_PATHS.add(path);
  }
  const KNOWN_INIT = new Set(["method", "credentials", "cache", "signal", "headers", "priority"]);
  const FRESH_CACHE = new Set([undefined, "default", "no-cache", "no-store"]);
  const NULL_BODY = new Set([204, 205, 304]);
  const SAFE_METHODS = new Set(["GET", "HEAD", "OPTIONS"]);
  // A finished read is reused this long, and only inside a boot or resume burst.
  const REPLAY_MS = 2500;
  const BOOT_MAX_MS = 20000;
  const BOOT_SETTLE_MS = 3000;
  const RESUME_BURST_MS = 4000;
  // One resume arrives as up to four events.
  const RESUME_SIGNALS_MS = 1000;

  function abortReason(signal) {
    return signal.reason || new DOMException("Aborted", "AbortError");
  }

  function createCoalescer(options) {
    const send = options.fetch;
    const base = options.base;
    const now = options.now || Date.now;
    const origin = new URL(base).origin;
    const entries = new Map();
    let burstUntil = now() + BOOT_MAX_MS;
    let lastWake = -Infinity;

    // Later reads never join or reuse what was requested before this point.
    // Callers already waiting on a dropped read still get their answer.
    function invalidate(prefix) {
      for (const [key, entry] of entries) {
        if (!prefix || entry.path.startsWith(prefix)) entries.delete(key);
      }
    }

    function endBurst() {
      burstUntil = 0;
      invalidate();
    }

    function wake() {
      const at = now();
      if (at - lastWake < RESUME_SIGNALS_MS) return;
      lastWake = at;
      invalidate();
      burstUntil = Math.max(burstUntil, at + RESUME_BURST_MS);
    }

    function sleep() {
      lastWake = -Infinity;
      invalidate();
    }

    function settleBoot() {
      burstUntil = Math.min(burstUntil, now() + BOOT_SETTLE_MS);
    }

    function sharedRequest(input, init) {
      if (typeof input !== "string" && !(input instanceof URL)) return null;
      const url = new URL(input, base);
      if (url.origin !== origin || !SHARED_PATHS.has(url.pathname)) return null;
      const opts = init || {};
      if (Object.keys(opts).some(key => opts[key] !== undefined && !KNOWN_INIT.has(key))) return null;
      if (opts.credentials === "omit" || !FRESH_CACHE.has(opts.cache)) return null;
      const headers = [...new Headers(opts.headers || {})];
      if (headers.some(([name]) => name !== "accept" && name !== "content-type")) return null;
      const path = url.pathname + url.search;
      return { path, key: path + "\n" + JSON.stringify(headers) };
    }

    function start(input, init, request) {
      const controller = new AbortController();
      const entry = { path: request.path, controller, waiting: 0, done: false, at: 0 };
      entry.answer = (async () => {
        const res = await send(input, { ...init, signal: controller.signal });
        const body = NULL_BODY.has(res.status) ? null : await res.arrayBuffer();
        return { body, ok: res.ok, status: res.status, statusText: res.statusText, headers: [...res.headers] };
      })();
      const settle = keep => {
        entry.done = true;
        entry.at = now();
        if (!keep && entries.get(request.key) === entry) entries.delete(request.key);
      };
      entry.answer.then(res => settle(res.ok && now() < burstUntil), () => settle(false));
      entries.set(request.key, entry);
      return entry;
    }

    function usable(entry) {
      if (!entry) return false;
      return !entry.done || (now() < burstUntil && now() - entry.at < REPLAY_MS);
    }

    async function subscribe(entry, request, signal) {
      let onAbort;
      entry.waiting += 1;
      const waits = [entry.answer];
      if (signal) {
        waits.push(new Promise((_, reject) => {
          onAbort = () => reject(abortReason(signal));
          signal.addEventListener("abort", onAbort, { once: true });
        }));
      }
      try {
        const res = await Promise.race(waits);
        return new Response(res.body, { status: res.status, statusText: res.statusText, headers: res.headers });
      } finally {
        entry.waiting -= 1;
        if (onAbort) signal.removeEventListener("abort", onAbort);
        // One caller giving up must not cancel the read for the others.
        if (!entry.done && entry.waiting === 0) {
          if (entries.get(request.key) === entry) entries.delete(request.key);
          entry.controller.abort();
        }
      }
    }

    async function mutate(input, init) {
      endBurst();
      try {
        return await send(input, init);
      } finally {
        endBurst();
      }
    }

    async function fetchShared(input, init) {
      const method = String(init?.method ?? input?.method ?? "GET").toUpperCase();
      if (!SAFE_METHODS.has(method)) {
        const sameOrigin = new URL(input?.url ?? input, base).origin === origin;
        // Standalone panels (notably the model catalog) use fetch directly. Route
        // their settings writes through the dashboard lock too. Its own request
        // already carries the deadline signal, including on an auth retry.
        const settings = root.fwColabSettings;
        if (method === "PATCH" && settings && input === settings.path && (!settings.signal || init.signal !== settings.signal)) {
          if (init.signal?.aborted) throw abortReason(init.signal);
          let response, submitted;
          if (typeof init.body === "string") {
            try { submitted = JSON.parse(init.body); } catch { /* Let the daemon validate the request. */ }
          }
          await settings.run(async signal => {
            if (init.signal) signal = AbortSignal.any([init.signal, signal]);
            response = await mutate(input, { ...init, signal });
            return response.clone();
          }, submitted);
          return response;
        }
        return sameOrigin ? mutate(input, init) : send(input, init);
      }
      const request = method === "GET" ? sharedRequest(input, init) : null;
      if (!request) return send(input, init);
      const signal = init?.signal;
      if (signal?.aborted) throw abortReason(signal);
      for (const [key, old] of entries) if (!usable(old)) entries.delete(key);
      return subscribe(entries.get(request.key) || start(input, init, request), request, signal);
    }

    return { fetch: fetchShared, invalidate, wake, sleep, settleBoot };
  }

  function install(win) {
    if (typeof win.fetch !== "function" || win.fwRequestCoalescer) return;
    const doc = win.document;
    const shared = createCoalescer({ fetch: win.fetch.bind(win), base: doc.baseURI || win.location.href });
    win.fetch = shared.fetch;
    win.fwRequestCoalescer = shared;
    if (doc.readyState === "complete") shared.settleBoot();
    else win.addEventListener("load", () => shared.settleBoot(), { once: true });
    win.addEventListener("online", shared.wake);
    win.addEventListener("pageshow", event => { if (event.persisted) shared.wake(); });
    doc.addEventListener("visibilitychange", () => (doc.hidden ? shared.sleep() : shared.wake()));
    doc.addEventListener("resume", shared.wake);
    // Whatever the user just asked for must be read after they asked.
    const onUser = event => {
      if (event.isTrusted && (event.type !== "keydown" || event.key === "Enter")) shared.invalidate();
    };
    for (const type of ["click", "change", "keydown"]) doc.addEventListener(type, onUser, true);
  }

  // Run once, when one of the elements (or IDs) is first about to be on screen.
  // An element inside a closed sheet or an inactive tab is not on screen.
  function whenShown(targets, run) {
    const list = (Array.isArray(targets) ? targets : [targets])
      .map(target => (typeof target === "string" ? root.document?.getElementById(target) : target))
      .filter(Boolean);
    if (!list.length || typeof root.IntersectionObserver !== "function") {
      run();
      return;
    }
    const observer = new root.IntersectionObserver(seen => {
      if (!seen.some(row => row.isIntersecting)) return;
      observer.disconnect();
      run();
    }, { rootMargin: "200px" });
    list.forEach(element => observer.observe(element));
  }

  // Runs the script named by <link rel="lazy-script" id="..."> once. The daemon puts the
  // content version in that link. A failed load can be tried again.
  const scriptLoads = new Map();
  function loadScript(id) {
    if (scriptLoads.has(id)) return scriptLoads.get(id);
    const load = new Promise((resolve, reject) => {
      const href = root.document.getElementById(id)?.href;
      if (!href) throw new Error("No lazy script " + id);
      const script = root.document.createElement("script");
      script.src = href;
      script.onload = () => resolve();
      script.onerror = () => {
        script.remove();
        reject(new Error("Could not load " + id));
      };
      root.document.head.appendChild(script);
    });
    scriptLoads.set(id, load);
    load.catch(() => scriptLoads.delete(id));
    return load;
  }

  // Loads the stylesheet named by <link rel="lazy-style" id="..."> once. The daemon puts the
  // content version in that link. A failed load can be tried again.
  const styleLoads = new Map();
  function loadStyle(id) {
    if (styleLoads.has(id)) return styleLoads.get(id);
    const load = new Promise((resolve, reject) => {
      const href = root.document.getElementById(id)?.href;
      if (!href) throw new Error("No lazy stylesheet " + id);
      const link = root.document.createElement("link");
      link.rel = "stylesheet";
      link.href = href;
      if (link.dataset) link.dataset.lazyStyleId = id;
      link.onload = () => resolve();
      link.onerror = () => {
        link.remove();
        reject(new Error("Could not load " + id));
      };
      root.document.head.appendChild(link);
    });
    styleLoads.set(id, load);
    load.catch(() => styleLoads.delete(id));
    return load;
  }

  const api = { createCoalescer, install, whenShown, loadScript, loadStyle, shareRoutes, SHARED_PATHS, REPLAY_MS };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  if (root.document) {
    root.fwWhenShown = whenShown;
    root.fwLoadScript = loadScript;
    root.fwLoadStyle = loadStyle;
    install(root);
    import("./generated/v1-routes.js").then(({ V1_ROUTES }) => shareRoutes(V1_ROUTES)).catch(() => {});
  }
})(globalThis);
