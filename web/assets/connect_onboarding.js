/* Connect panel: shown when this page cannot reach the Orbis daemon on this
 * computer, or reaches it from another origin and is not paired yet.
 * Pairing protocol inspired by azakhary/humanoit (MIT), companion/pairing.mjs. */
(function () {
  "use strict";

  const SERVER_URL_KEY = "fw_server_url_override_v1";
  const TOKEN_KEY = "fw_pairing_token_v1";
  const DEFAULT_DAEMON_BASE = "http://127.0.0.1:39180";
  const APPROVED_MESSAGE = "orbis-pairing-approved";
  const DENIED_MESSAGE = "orbis-pairing-denied";
  const PROBE_TIMEOUT_MS = 4000;
  const PANEL_ID = "fwConnectPanel";
  const INSTALL_URL = "https://raw.githubusercontent.com/AriJaeKim/orbis/main/install";

  function detectOs(nav) {
    const hint = String(nav?.userAgentData?.platform || nav?.platform || "").toLowerCase();
    const ua = String(nav?.userAgent || "").toLowerCase();
    const text = hint + " " + ua;
    if (/android|iphone|ipad|ipod/.test(text)) return "mobile";
    if (text.includes("win")) return "windows";
    if (text.includes("mac")) return "macos";
    if (/linux|x11|cros/.test(text)) return "linux";
    return "unknown";
  }

  function bootstrapCommand(os) {
    if (os === "windows") {
      return {
        shell: "PowerShell",
        command: "irm " + INSTALL_URL + ".ps1 | iex; fw-daemon --run",
      };
    }
    return {
      shell: os === "macos" ? "Terminal" : "a terminal",
      command: "curl -fsSL " + INSTALL_URL + '.sh | sh && "$HOME/.fleet-watch/bin/fw-daemon" --run',
    };
  }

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

  function isLoopbackHost(host) {
    const h = String(host || "").toLowerCase().replace(/^\[|\]$/g, "");
    return h === "localhost" || h === "::1" || /^127(\.\d{1,3}){3}$/.test(h);
  }

  function daemonBase(win) {
    let saved = "";
    try { saved = String(win?.localStorage?.getItem(SERVER_URL_KEY) || "").trim(); } catch (_) {}
    const loc = win?.location;
    for (const candidate of [saved, loc?.origin]) {
      try {
        const url = new URL(candidate);
        const served = candidate === saved || isLoopbackHost(url.hostname);
        if (/^https?:$/.test(url.protocol) && served) return url.origin;
      } catch (_) {}
    }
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
      health: (base, init) => request(V1_ROUTES.getHealth, base, init, fetchImpl),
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
    const state = { status: "checking", grant: null, error: "", showCommand: false, remember: false };
    let popup = null;

    const base = () => daemonBase(win);
    const pageOrigin = () => win.location.origin;
    const crossOrigin = () => base() !== pageOrigin();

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

    async function probe() {
      const ctl = typeof AbortController === "function" ? new AbortController() : null;
      const timer = ctl ? setTimeout(() => ctl.abort(), PROBE_TIMEOUT_MS) : null;
      try {
        await calls.health(base(), {
          cache: "no-store", mode: crossOrigin() ? "no-cors" : "same-origin", signal: ctl?.signal,
        });
        return true;
      } catch (_) {
        return false;
      } finally {
        if (timer) clearTimeout(timer);
      }
    }

    function set(patch) {
      Object.assign(state, patch);
      render();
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
          status: down ? "unreachable" : "needs-pairing", grant: null,
          error: down ? "" : String(err.message || err),
        });
      }
      set({ status: "pending", grant, error: "" });
      const target = base() + "/?pair=" + encodeURIComponent(grant.grant_id);
      if (popup && !popup.closed) popup.location.href = target;
      else set({ error: "The approval window was blocked. Allow pop-ups for this site, then press Connect." });
    }

    async function connect() {
      set({ status: "checking", error: "" });
      if (!(await probe())) return set({ status: "unreachable" });
      if (!crossOrigin()) {
        set({ status: "connected" });
        return win.location.reload?.();
      }
      if (stored()) return set({ status: "connected" });
      return pair();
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
      if (!(await probe())) return set({ status: "unreachable" });
      if (crossOrigin() && !stored()) return set({ status: "needs-pairing" });
      return set({ status: "connected" });
    }

    function el(tag, text, className) {
      const node = doc.createElement(tag);
      if (text != null) node.textContent = text;
      if (className) node.className = className;
      return node;
    }

    function button(id, label, onClick, className) {
      const btn = el("button", label, className || "keycap-btn");
      btn.id = id;
      btn.type = "button";
      btn.onclick = onClick;
      return btn;
    }

    function commandBlock() {
      const boot = bootstrapCommand(os);
      const wrap = el("div");
      wrap.id = "fwConnectCommand";
      if (os === "mobile") {
        wrap.append(el("div", "Orbis runs on a computer. Open this page on that computer.", "setting-desc"));
        return wrap;
      }
      const code = el("code", boot.command, "mono");
      code.id = "fwConnectCommandText";
      code.style.cssText = "display:block;padding:8px;overflow-wrap:anywhere;user-select:all;";
      const copy = button("fwConnectCopyBtn", "Copy", async () => {
        try {
          await nav.clipboard.writeText(boot.command);
          copy.textContent = "Copied";
        } catch (_) {
          copy.textContent = "Select and copy";
        }
      }, "mini-btn");
      wrap.append(
        el("div", "Paste this into " + boot.shell + " on this computer, then press Connect.", "setting-desc"),
        code, copy,
      );
      return wrap;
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
      checking: "Looking for Orbis on this computer…",
      unreachable: "Orbis isn't running on this computer yet",
      "needs-pairing": "Connect this page to Orbis",
      pending: "Approve this page in the Orbis window",
      connected: "Connected to Orbis",
    };

    function render() {
      let panel = doc.getElementById(PANEL_ID);
      if (state.status === "connected" || (state.status === "checking" && !panel)) {
        if (panel) panel.hidden = true;
        return;
      }
      if (!panel) {
        panel = el("section", null, "setting-group");
        panel.id = PANEL_ID;
        panel.setAttribute("role", "dialog");
        panel.setAttribute("aria-label", "Connect to Orbis");
        panel.style.cssText = "position:fixed;right:16px;bottom:16px;z-index:9000;max-width:440px;"
          + "max-height:80vh;overflow:auto;padding:16px;display:flex;flex-direction:column;gap:10px;";
        doc.body.appendChild(panel);
      }
      panel.hidden = false;
      const parts = [el("div", HEADLINES[state.status], "setting-group-label")];
      if (state.status === "pending" && state.grant) {
        const origin = el("div", "Requesting page: " + state.grant.origin, "tag mono");
        origin.id = "fwConnectOrigin";
        parts.push(origin, el("div", "Check that the Orbis window shows the same address.", "setting-desc"));
      }
      if (state.status === "unreachable") {
        parts.push(el("div", "Start Orbis, then press Connect. Nothing leaves this computer.", "setting-desc"));
      }
      if (state.error) {
        const error = el("div", state.error, "setting-desc");
        error.id = "fwConnectError";
        error.setAttribute("role", "alert");
        parts.push(error);
      }
      if (crossOrigin() && state.status !== "pending") {
        const label = el("label", null, "setting-desc");
        const box = el("input");
        box.id = "fwConnectRemember";
        box.type = "checkbox";
        box.checked = state.remember;
        box.onchange = () => { state.remember = !!box.checked; };
        label.append(box, el("span", " Remember this connection on this browser"));
        parts.push(label);
      }
      const actions = el("div");
      actions.style.cssText = "display:flex;gap:8px;flex-wrap:wrap;";
      actions.append(
        button("fwConnectBtn", state.status === "pending" ? "Try again" : "Connect", connect, "keycap-btn is-accent"),
        button("fwConnectShowCommandBtn", state.showCommand ? "Hide command" : "Show command", () => {
          set({ showCommand: !state.showCommand });
        }),
      );
      parts.push(actions);
      if (state.showCommand) parts.push(commandBlock());
      if (state.status !== "checking") parts.push(recoveryBlock());
      panel.replaceChildren(...parts);
    }

    return { state, os, browser, base, crossOrigin, probe, connect, disconnect, start, authHeaders, stored, render };
  }

  const exported = {
    APPROVED_MESSAGE, DENIED_MESSAGE, DEFAULT_DAEMON_BASE, SERVER_URL_KEY, TOKEN_KEY,
    detectOs, bootstrapCommand, detectBrowser, recoverySteps, daemonBase, isLoopbackHost, refusal, createController,
  };
  if (typeof module !== "undefined" && module.exports) module.exports = exported;

  if (typeof window !== "undefined" && typeof document !== "undefined") {
    window.fwPairingReady = import("./generated/v1-routes.js").then(({ V1_ROUTES }) => {
      const controller = createController({ window, document, api: api(V1_ROUTES) });
      window.fwPairing = controller;
      const begin = () => controller.start();
      if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", begin, { once: true });
      else begin();
      return controller;
    });
  }
})();
