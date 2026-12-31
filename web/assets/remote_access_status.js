/* Login & Remote Access: reads /v1/auth/status and explains what remote access needs.
   - Settings > General card (#settingsLoginAccessGroup): Login on/off, signed in or not,
     and whether this page was opened from this machine (loopback) or remotely.
   - /v1/live 401 handling: when the daemon refuses a remote origin and Login is not
     enabled on the host, the reconnect pill says so instead of "Reconnecting to Tailscale…".
     If Login is enabled, the existing sign-in gate (auth_gate.js) takes over.
   No host names, addresses or paths are hardcoded; the origin shown is the page's own. */
(function (root, factory) {
  "use strict";
  const api = factory(root);
  if (typeof module === "object" && module.exports) module.exports = api;
  if (root && root.document && typeof root.document.getElementById === "function") {
    root.fwRemoteAccess = api;
    api.mount(root);
  }
})(typeof window !== "undefined" ? window : globalThis, function (host) {
  "use strict";

  const HTTP_UNAUTHORIZED = 401;
  const LOGIN_REQUIRED_TEXT = "Enable Login on the host computer, then sign in here.";
  const RECONNECT_TEXT = "Reconnecting to Tailscale…";
  const LOGIN_REQUIRED_STATE = "login-required";
  const IDS = Object.freeze({
    card: "settingsLoginAccessGroup",
    tag: "fwLoginAccessTag",
    detail: "fwLoginAccessDetail",
    help: "fwLoginAccessHelp",
    origin: "fwLoginAccessOrigin",
    pill: "fwTailscaleReconnectPill",
    pillText: "fwTailscaleReconnectText",
    settingsBackdrop: "settingsBackdrop",
  });
  const guide = typeof module !== "undefined" && module.exports
    ? require("./connect_guide.js") : host.fwConnectGuide;
  const { isLoopbackHost } = guide;

  /* fwPanelRead throws Error("HTTP <status>"); pull the status back out. */
  function httpStatusFromError(err) {
    const text = String((err && err.message) || err || "");
    const m = /\bHTTP (\d{3})\b/.exec(text);
    return m ? Number(m[1]) : null;
  }

  function classifyLiveAuthFailure(input) {
    const { httpStatus, authEnabled, hostname } = input || {};
    if (httpStatus !== HTTP_UNAUTHORIZED) return null;
    if (authEnabled !== false || isLoopbackHost(hostname)) return null;
    return LOGIN_REQUIRED_STATE;
  }

  /* Card copy for one /v1/auth/status reading (null data = could not read). */
  function describeAuthStatus(data, hostname) {
    const local = isLoopbackHost(hostname);
    const where = local ? "Opened on this computer." : "Host: " + String(hostname || "unknown") + ".";
    if (!data || typeof data.enabled !== "boolean") {
      return { state: "unknown", tag: "Unknown", tone: "amber", detail: "Could not read login status. " + where, showHelp: false };
    }
    if (data.enabled) {
      const signedIn = data.authenticated === true;
      return {
        state: signedIn ? "enabled-signed-in" : "enabled-signed-out",
        tag: signedIn ? "Login on · signed in" : "Login on · signed out",
        tone: signedIn ? "ok" : "amber",
        detail: "Login is enabled on the host. Remote devices (Tailscale) sign in before they can read data. " + where,
        showHelp: false,
      };
    }
    return {
      state: local ? "disabled-local" : "disabled-remote",
      tag: "Login off",
      tone: local ? "" : "danger",
      detail: local
        ? "You can use Orbis here. Enable Login to connect from other devices."
        : "Login is off on " + hostname + ".",
      showHelp: true,
    };
  }

  function mount(win) {
    const doc = win.document;
    const $ = (id) => doc.getElementById(id);
    const state = { loginRequired: false, inFlight: null, last: null, gen: 0 };

    function hostname() {
      try { return win.location.hostname; } catch (_) { return ""; }
    }

    async function authStatusPath() {
      const { V1_ROUTES } = win.V1_ROUTES ? { V1_ROUTES: win.V1_ROUTES } : await import("./generated/v1-routes.js");
      return V1_ROUTES && V1_ROUTES.getAuthStatus;
    }

    async function readStatus() {
      if (state.inFlight) return state.inFlight;
      state.inFlight = (async () => {
        try {
          const url = await authStatusPath();
          if (!url) return null;
          const res = await win.fetch(url, { credentials: "same-origin", cache: "no-store" });
          return res && res.ok ? await res.json() : null;
        } catch (_) {
          return null;
        } finally {
          state.inFlight = null;
        }
      })();
      return state.inFlight;
    }

    function renderCard(data) {
      const tag = $(IDS.tag);
      if (!tag) return;
      const view = describeAuthStatus(data, hostname());
      tag.textContent = view.tag;
      tag.classList.remove("ok", "amber", "danger");
      if (view.tone) tag.classList.add(view.tone);
      const detail = $(IDS.detail);
      if (detail) detail.textContent = view.detail;
      const help = $(IDS.help);
      if (help) {
        help.hidden = !view.showHelp;
        if (view.state === "disabled-local") help.textContent = "Setup needs one terminal command on this computer. Save the recovery codes privately.";
        if (view.state === "disabled-remote") {
          const link = doc.createElement("a");
          link.href = link.textContent = guide.setupLink(win.location.origin);
          link.rel = "noreferrer";
          link.target = "_blank";
          help.replaceChildren("Open this on " + hostname() + " itself and select Enable Login. ", link);
        }
      }
      win.fwRenderLoginSetup?.(data);
      const origin = $(IDS.origin);
      if (origin) {
        try { origin.textContent = win.location.origin; } catch (_) { origin.textContent = ""; }
      }
      const card = $(IDS.card);
      if (card) card.dataset.fwAuthState = view.state;
    }

    function pillText() {
      return state.loginRequired ? LOGIN_REQUIRED_TEXT : "";
    }

    function applyPill() {
      const pill = $(IDS.pill);
      const text = $(IDS.pillText);
      if (!pill || !text) return;
      if (state.loginRequired) {
        pill.dataset.fwState = LOGIN_REQUIRED_STATE;
        pill.title = LOGIN_REQUIRED_TEXT;
        if (win.fwPairing?.needsLogin?.()) pill.hidden = true;
        text.textContent = LOGIN_REQUIRED_TEXT;
      } else if (pill.dataset.fwState === LOGIN_REQUIRED_STATE) {
        delete pill.dataset.fwState;
        pill.title = "Tap to retry live Tailscale connection";
        text.textContent = RECONNECT_TEXT;
      }
    }

    async function refresh() {
      const data = await readStatus();
      state.last = data;
      renderCard(data);
      return data;
    }

    /* Called from the /v1/live poll error handler with the thrown error. */
    async function checkLiveFailure(err) {
      if (httpStatusFromError(err) !== HTTP_UNAUTHORIZED) return null;
      const gen = state.gen;
      const data = await refresh();
      if (state.gen !== gen) return null;
      const verdict = classifyLiveAuthFailure({
        httpStatus: HTTP_UNAUTHORIZED,
        authEnabled: data && typeof data.enabled === "boolean" ? data.enabled : undefined,
        hostname: hostname(),
      });
      state.loginRequired = verdict === LOGIN_REQUIRED_STATE;
      if (state.loginRequired) win.fwPairing?.requireLogin?.(false);
      applyPill();
      if (data && data.enabled === true && typeof win.__fwCheckAuthGate === "function") {
        try { win.__fwCheckAuthGate(); } catch (_) {}
      }
      return verdict;
    }

    function clear() {
      state.gen += 1;
      if (!state.loginRequired) return;
      state.loginRequired = false;
      applyPill();
    }

    const refreshBtn = doc.getElementById("fwLoginAccessRefreshBtn");
    if (refreshBtn) refreshBtn.addEventListener("click", () => { refresh(); });
    win.addEventListener("fw:live-connected", clear);
    const backdrop = $(IDS.settingsBackdrop);
    if (backdrop && typeof win.MutationObserver === "function") {
      let wasOpen = backdrop.classList.contains("is-open");
      new win.MutationObserver(() => {
        const open = backdrop.classList.contains("is-open");
        if (open && !wasOpen) refresh();
        wasOpen = open;
      }).observe(backdrop, { attributes: true, attributeFilter: ["class"] });
    }
    if ($(IDS.card)) refresh();
    return { refresh, checkLiveFailure, clear, pillText, state };
  }

  let mounted = null;
  return {
    LOGIN_REQUIRED_TEXT,
    isLoopbackHost,
    httpStatusFromError,
    classifyLiveAuthFailure,
    describeAuthStatus,
    mount(win) { mounted = mount(win); return mounted; },
    checkLiveFailure(err) { return mounted ? mounted.checkLiveFailure(err) : Promise.resolve(null); },
    pillText() { return mounted ? mounted.pillText() : ""; },
    refresh() { return mounted ? mounted.refresh() : Promise.resolve(null); },
  };
});
