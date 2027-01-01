/* Resolve the page's own daemon before attempting local pairing from a static site.
 * Pairing protocol inspired by azakhary/humanoit (MIT), companion/pairing.mjs. */
(function () {
  "use strict";

  const SERVER_URL_KEY = "fw_server_url_override_v1";
  const TOKEN_KEY = "fw_pairing_token_v1";
  const guide = typeof module !== "undefined" && module.exports
    ? require("./connect_guide.js") : window.fwConnectGuide;
  const domHelpers = typeof module !== "undefined" && module.exports
    ? require("./dom_helpers.js") : null;
  const { DEFAULT_DAEMON_BASE, detectOs, bootstrapCommand, isLoopbackHost } = guide;
  const APPROVED_MESSAGE = "orbis-pairing-approved";
  const DENIED_MESSAGE = "orbis-pairing-denied";
  const PROBE_TIMEOUT_MS = 4000;
  const PANEL_ID = "fwConnectPanel";

  function detectBrowser(nav) {
    if (nav?.brave) return "brave";
    const brands = (nav?.userAgentData?.brands || []).map(b => String(b.brand).toLowerCase());
    const ua = String(nav?.userAgent || "").toLowerCase();
    if (brands.some(b => b.includes("brave"))) return "brave";
    if (brands.some(b => b.includes("edge")) || ua.includes("edg/")) return "edge";
    if (ua.includes("firefox/")) return "firefox";
    if (brands.some(b => b.includes("chrome")) || ua.includes("chrome/")) return "chrome";
    if (ua.includes("safari/")) return "safari";
    return "unknown";
  }

  function recoverySteps(browser) {
    const steps = [];
    if (browser === "chrome" || browser === "edge") {
      const name = browser === "edge" ? "Edge" : "Chrome";
      steps.push({
        id: "apps-on-device",
        title: name + ": allow \"Apps on device\"",
        text: "Click the icon at the left of the address bar, open Site settings, and set "
          + "\"Apps on device\" to Allow. Then press Connect again.",
      });
    }
    if (browser === "brave") {
      steps.push({
        id: "brave-shields",
        title: "Brave: let this page reach localhost",
        text: "Click the Shields (lion) icon in the address bar. Turn Shields down for this site, "
          + "or allow localhost JavaScript and cookies. Then press Connect again.",
      });
    }
    if (browser === "safari" || browser === "firefox" || browser === "unknown") {
      steps.push({
        id: "local-network",
        title: "Allow this page to reach this computer",
        text: "If the browser asks to connect to devices or apps on this computer, choose Allow. "
          + "Chrome, Edge or Brave work best for this.",
      });
    }
    steps.push({
      id: "popup",
      title: "Allow the approval window",
      text: "Connect opens a small Orbis window where you approve this page. If nothing opens, "
        + "allow pop-ups for this site in the address bar, then press Connect again.",
    });
    return steps;
  }

  function daemonBase(win, hosted = false) {
    const origin = win?.location?.origin;
    if (!hosted && /^https?:\/\//.test(origin)) return origin;
    let saved = "";
    try { saved = String(win?.localStorage?.getItem(SERVER_URL_KEY) || "").trim(); } catch (_) {}
    try {
      const url = new URL(saved);
      if (/^https?:$/.test(url.protocol)) return url.origin;
    } catch (_) {}
    return DEFAULT_DAEMON_BASE;
  }

  function isFetchFailure(err) {
    return err instanceof TypeError || /failed to fetch|networkerror|load failed/i.test(String(err?.message));
  }

  function refusal(code) {
    if (code === "too_many_pending_pairings") {
      return "Too many pages are waiting for approval. Wait two minutes, then press Connect.";
    }
    if (code === "loopback_only") return "Connecting only works from the computer Orbis runs on.";
    return "Orbis refused the request (" + (code || "unknown reason") + ").";
  }

  // The generated route stays the first argument so tools/feature_reality can follow each call.
  function request(route, base, init, fetchImpl) {
    const url = base ? base + route : route;
    if (fetchImpl) return fetchImpl(url, init);
    return fetch(url, init);
  }

  function api(V1_ROUTES, fetchImpl) {
    return {
      status: (base, init) => request(V1_ROUTES.getAuthStatus, base, init, fetchImpl),
      peers: init => request(V1_ROUTES.getPeers, "", init, fetchImpl),
      health: (base, init) => request(V1_ROUTES.getHealth, base, init, fetchImpl),
      sessions: (base, init) => request(V1_ROUTES.getPairingSessions, base, init, fetchImpl),
      begin: (base, init) => request(V1_ROUTES.postPairingBegin, base, init, fetchImpl),
      disconnect: (base, init) => request(V1_ROUTES.postPairingDisconnect, base, init, fetchImpl),
    };
  }

  function createController(env) {
    const win = env.window;
    const doc = env.document;
    const calls = env.api || api(env.routes, env.fetch);
    const nav = env.navigator || win.navigator;
    const os = detectOs(nav);
    const browser = detectBrowser(nav);
    const state = { status: "checking", grant: null, error: "", remember: false, dismissed: false };
    let popup = null;
    let hosted = false;
    let identified = false;
    const base = () => daemonBase(win, hosted);
    const pageOrigin = () => win.location.origin;
    const crossOrigin = () => base() !== pageOrigin();
    const needsLogin = () => ["remote-setup", "sign-in"].includes(state.status);
    const offline = () => isLoopbackHost(new URL(base()).hostname) ? "unreachable" : "remote-offline";

    const failover = win.fwPeerFailover?.create({
      win, doc, calls, serverKey: SERVER_URL_KEY,
      enabled: () => !state.dismissed && !crossOrigin() && !win.fwDemoActive?.(),
    });

    function stored() {
      for (const store of [win.sessionStorage, win.localStorage]) {
        try {
          const saved = JSON.parse(store.getItem(TOKEN_KEY) || "null");
          const live = saved && saved.base === base() && typeof saved.token === "string"
            && (!saved.expires_at || saved.expires_at * 1000 > Date.now());
          if (live) return saved;
        } catch (_) {}
      }
      return null;
    }

    function forget() {
      for (const store of [win.sessionStorage, win.localStorage]) {
        try { store.removeItem(TOKEN_KEY); } catch (_) {}
      }
    }

    function authHeaders() {
      const saved = stored();
      return saved ? { Authorization: "Bearer " + saved.token } : {};
    }

    async function read(send, opaque = false, headers = null) {
      const ctl = typeof AbortController === "function" ? new AbortController() : null;
      const timer = ctl ? setTimeout(() => ctl.abort(), PROBE_TIMEOUT_MS) : null;
      try {
        const res = await send(base(), {
          cache: "no-store", mode: headers ? "cors" : opaque ? "no-cors" : "same-origin", signal: ctl?.signal,
          credentials: opaque || headers ? "omit" : "same-origin", ...(headers && { headers }),
        });
        if (opaque) return { reachable: true };
        const data = res.ok || res.status === 401 ? await res.json().catch(() => null) : null;
        return { status: res.status, data };
      } catch (_) {
        return null;
      } finally {
        if (timer) clearTimeout(timer);
      }
    }

    function firstRun() {
      if (new URLSearchParams(win.location.search).has("pair")) return false;
      if (win.location.hash === "#login") return true;
      try { return win.localStorage.getItem("fw_live_onboarded_v13") !== "1"; }
      catch (_) { return true; }
    }

    async function probe() {
      if (!crossOrigin()) {
        const url = new URL(pageOrigin());
        const local = isLoopbackHost(url.hostname);
        const auth = await read(calls.status);
        if (typeof auth?.data?.enabled === "boolean") {
          identified = true;
          if (auth.data.enabled) return auth.data.authenticated === true ? "connected" : "sign-in";
          if (!local) return "remote-setup";
          return firstRun() ? "local-setup" : "connected";
        }
        const health = await read(calls.health);
        if (local) return health?.status === 200 ? "connected" : "unreachable";
        // A static page can return its HTML shell with a 200 for both API routes.
        // Never redirect an identified daemon, a 401 or an outage to the viewer.
        if ([auth, health].some(r => r?.status === 401 || (r?.data && typeof r.data === "object"))) {
          identified = true;
        }
        if (identified || url.hostname.endsWith(".ts.net") || !health || !auth
          || auth.status >= 500 || health.status >= 500) {
          return health || auth ? "remote-unknown" : "remote-offline";
        }
        hosted = true;
      }
      if (!await read(calls.health, true)) return offline();
      return checkPairing();
    }

    // A daemon restart drops temporary pairings, so ask the daemon before trusting a saved token.
    async function checkPairing(depth = 0) {
      const saved = stored();
      if (!saved) return "needs-pairing";
      const reply = await read(calls.sessions, false, { Authorization: "Bearer " + saved.token });
      // Disconnect, or a new approval, may have replaced the token during the request.
      if (stored()?.token !== saved.token) {
        if (!stored()) return "needs-pairing";
        return depth < 2 ? checkPairing(depth + 1) : "pairing-unknown";
      }
      const hasId = typeof saved.session_id === "string" && saved.session_id.length > 0;
      const listed = hasId && Array.isArray(reply?.data?.sessions) && reply.data.sessions.some(s => s
        && s.session_id === saved.session_id
        && (s.expires_at === null || (typeof s.expires_at === "number"
          && Number.isFinite(s.expires_at) && s.expires_at * 1000 > Date.now())));
      if (reply?.status === 200 && listed) return "connected";
      if (reply?.status === 401 || reply?.status === 403) {
        forget();
        state.remember = saved.remembered === true;
        return "needs-pairing";
      }
      if (reply && reply.status !== 200) return offline();
      // No usable answer: a slow daemon, one before 0.9 that hides the refusal behind CORS, or
      // another server on this port. Keep the token and let the owner check again or connect.
      if (!reply && !await read(calls.health, true)) return offline();
      state.remember = saved.remembered === true;
      return "pairing-unknown";
    }

    function set(patch) {
      Object.assign(state, patch);
      render();
      if (patch.status === "remote-offline" || patch.status === "unreachable") failover?.offline();
      if (patch.status === "connected") failover?.refresh();
    }

    function finish(data) {
      if (data.type === DENIED_MESSAGE) {
        return set({ status: "needs-pairing", grant: null, error: "The request was not approved." });
      }
      const record = {
        base: base(), token: data.token, session_id: data.session_id,
        remembered: !!data.remembered, expires_at: data.expires_at || null,
      };
      forget();
      try {
        (record.remembered ? win.localStorage : win.sessionStorage).setItem(TOKEN_KEY, JSON.stringify(record));
      } catch (_) {}
      set({ status: "connected", grant: null, error: "" });
      win.dispatchEvent?.(new win.CustomEvent("fw:pairing-connected", { detail: { origin: base() } }));
    }

    function onMessage(event) {
      const data = event.data;
      if (event.origin !== base() || !data || !state.grant) return;
      if (data.grant_id !== state.grant.grant_id) return;
      if (data.type !== APPROVED_MESSAGE && data.type !== DENIED_MESSAGE) return;
      if (data.type === APPROVED_MESSAGE && typeof data.token !== "string") return;
      finish(data);
    }

    async function pair() {
      // Open the window inside the click so pop-up blockers allow it; point it at the daemon after begin.
      popup = win.open("about:blank", "orbisPairing", "popup,width=460,height=560");
      let grant;
      try {
        const resp = await calls.begin(base(), {
          method: "POST", cache: "no-store", headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ origin: pageOrigin(), remember: state.remember }),
        });
        const body = await resp.json().catch(() => ({}));
        if (!resp.ok) throw new Error(refusal(body?.error?.code));
        grant = body;
      } catch (err) {
        popup?.close?.();
        const down = isFetchFailure(err);
        return set({
          status: down ? offline() : "needs-pairing", grant: null,
          error: down ? "" : String(err.message || err),
        });
      }
      set({ status: "pending", grant, error: "" });
      const target = base() + "/?pair=" + encodeURIComponent(grant.grant_id);
      if (popup && !popup.closed) popup.location.href = target;
      else set({ error: "The approval window was blocked. Allow pop-ups for this site, then press Connect." });
    }

    async function check(retry) {
      if (retry) set({ status: "checking", error: "" });
      const status = await probe();
      if (retry && status === "needs-pairing") return pair();
      if (status === "sign-in") await win.__fwCheckAuthGate?.();
      set({ status });
      if (status === "local-setup" && win.location.hash === "#login") openLogin();
      if (retry && status === "connected" && !crossOrigin()) win.location.reload?.();
    }

    function openLogin() {
      if (win.fwOpenLoginSetup?.()) set({ status: "connected" });
      else set({ error: "Open Settings → General → Login & Remote Access." });
    }

    function connect() {
      state.dismissed = false;
      return check(true);
    }

    async function disconnect() {
      const headers = authHeaders();
      forget();
      set({ status: "needs-pairing", grant: null, error: "" });
      if (!headers.Authorization) return false;
      try {
        const resp = await calls.disconnect(base(), {
          method: "POST", cache: "no-store",
          headers: { ...headers, "Content-Type": "application/json" }, body: "{}",
        });
        return resp.ok;
      } catch (_) {
        return false;
      }
    }

    async function start() {
      win.addEventListener("message", onMessage);
      if (win.fwDemoActive?.()) return set({ status: "connected" });
      failover?.start();
      win.addEventListener("hashchange", () => {
        if (win.location.hash === "#login" && !crossOrigin() && isLoopbackHost(new URL(base()).hostname)) {
          check(false);
        }
      });
      await check(false);
      if (state.status === "connected" && win.location.hash !== "#login" && firstRun()) win.fwStartFirstTour?.();
    }

    function requireLogin(enabled) {
      if (crossOrigin() || (!enabled && isLoopbackHost(new URL(base()).hostname))) return;
      if (!enabled && doc.getElementById("fwAuthLoginOverlay")) return;
      const status = enabled ? "sign-in" : "remote-setup";
      if (state.status !== status || enabled) set({ status, error: "" });
    }

    const fwTextClass = (win && win.fwElTextClass) || (typeof window !== "undefined" && window.fwElTextClass) || domHelpers?.fwElTextClass;
    const el = (tag, text, className) => typeof fwTextClass === "function"
      ? fwTextClass(tag, text, className, doc)
      : Object.assign(doc.createElement(tag), text != null ? { textContent: String(text) } : null, className ? { className } : null);

    function button(id, label, onClick, className) {
      const btn = el("button", label, className || "keycap-btn");
      btn.id = id;
      btn.type = "button";
      btn.onclick = onClick;
      return btn;
    }

    function recoveryBlock() {
      const wrap = el("div");
      wrap.id = "fwConnectRecovery";
      wrap.append(el("div", "Orbis is running but this page still can't reach it?", "setting-group-label"));
      for (const step of recoverySteps(browser)) {
        const row = el("div", null, "setting-desc");
        row.dataset.step = step.id;
        row.append(el("strong", step.title + ". "), el("span", step.text));
        wrap.append(row);
      }
      return wrap;
    }

    const HEADLINES = {
      checking: "Checking Orbis…",
      "needs-pairing": "Connect this page to Orbis",
      "pairing-unknown": "Couldn't confirm this page's connection to Orbis",
      pending: "Approve this page in the Orbis window",
      connected: "Connected to Orbis",
    };

    function render() {
      let panel = doc.getElementById(PANEL_ID);
      const signedOut = state.status === "sign-in";
      if (state.dismissed || state.status === "connected" || (signedOut && doc.getElementById("fwAuthLoginOverlay"))
        || (state.status === "checking" && !panel)) {
        if (panel) {
          panel.hidden = true;
          panel.replaceChildren();
        }
        return;
      }
      if (!panel) {
        panel = el("section", null, "setting-group");
        panel.id = PANEL_ID;
        panel.setAttribute("role", "dialog");
        panel.setAttribute("aria-label", "Connect to Orbis");
        doc.body.appendChild(panel);
      }
      panel.hidden = false;
      panel.dataset.status = state.status;
      const dismiss = button("fwConnectDismiss", "\u00d7", () => set({ dismissed: true }));
      dismiss.setAttribute("aria-label", "Dismiss Connect");
      const parts = [dismiss];
      if (signedOut) parts.push(el("h2", "Sign in to Orbis"));
      if (HEADLINES[state.status]) parts.push(el("div", HEADLINES[state.status], "setting-group-label"));
      else parts.push(guide.content(env, {
        status: state.status, origin: base(), retry: connect, openLogin,
        skip() {
          set({ status: "connected" });
          win.fwStartFirstTour?.();
        },
      }));
      if (state.status === "pending" && state.grant) {
        const origin = el("div", "Requesting page: " + state.grant.origin, "tag mono");
        origin.id = "fwConnectOrigin";
        parts.push(origin, el("div", "Check that the Orbis window shows the same address.", "setting-desc"));
      }
      if (state.error) {
        const error = el("div", state.error, "setting-desc");
        error.id = "fwConnectError";
        error.setAttribute("role", "alert");
        parts.push(error);
      }
      if (crossOrigin() && ["needs-pairing", "pairing-unknown", "unreachable"].includes(state.status)) {
        const label = el("label", null, "setting-desc");
        const box = el("input");
        box.id = "fwConnectRemember";
        box.type = "checkbox";
        box.checked = state.remember;
        box.onchange = () => { state.remember = !!box.checked; };
        label.append(box, el("span", " Remember this connection on this browser"));
        parts.push(label);
      }
      if (signedOut) parts.push(button("fwConnectBtn", "Sign in", connect, "keycap-btn is-accent"));
      if (["needs-pairing", "pending"].includes(state.status)) {
        const label = state.status === "pending" ? "Try again" : "Connect";
        parts.push(button("fwConnectBtn", label, connect, "keycap-btn is-accent"));
      }
      if (state.status === "pairing-unknown") {
        parts.push(el("div", "Check again first. If that doesn't help, connect this page again.", "setting-desc"),
          button("fwConnectRetry", "Check again", connect, "keycap-btn is-accent"), button("fwConnectBtn", "Connect", () => pair()));
      }
      if (["needs-pairing", "pairing-unknown", "pending", "unreachable"].includes(state.status)) parts.push(recoveryBlock());
      panel.replaceChildren(...parts);
    }

    return {
      state, os, browser, base, crossOrigin, needsLogin, requireLogin, failover,
      probe, connect, disconnect, start, authHeaders, stored, render,
    };
  }

  const exported = {
    APPROVED_MESSAGE, DENIED_MESSAGE, DEFAULT_DAEMON_BASE, SERVER_URL_KEY, TOKEN_KEY,
    detectOs, bootstrapCommand, detectBrowser, recoverySteps, daemonBase, isLoopbackHost, refusal, createController,
  };
  if (typeof module !== "undefined" && module.exports) module.exports = exported;

  if (typeof window !== "undefined" && typeof document !== "undefined") {
    // This deferred script runs before the Login form module. Wait for both
    // before resolving a #login link, even when the route module is cached.
    const ready = document.readyState === "complete" ? null
      : new Promise(resolve => document.addEventListener("DOMContentLoaded", resolve, { once: true }));
    window.fwPairingReady = (async () => {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const controller = createController({ window, document, api: api(V1_ROUTES) });
      window.fwPairing = controller;
      await ready;
      await controller.start();
      return controller;
    })();
  }
})();
