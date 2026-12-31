"use strict";

const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const connect = require("../web/assets/connect_onboarding.js");
const approval = require("../web/assets/pairing_approval.js");
const cards = require("../web/assets/onboarding_cards.js");

const ROUTES = {
  getAuthStatus: "/v1/auth/status",
  getHealth: "/v1/health", getDoctor: "/v1/doctor", getProjects: "/v1/projects",
  postPairingBegin: "/v1/pairing/begin", postPairingApprove: "/v1/pairing/approve",
  postPairingDisconnect: "/v1/pairing/disconnect", getPairingSessions: "/v1/pairing/sessions",
};
const DAEMON = "http://127.0.0.1:39180";
const PAGE = "https://app.example.test";
const REMOTE = "https://office.example.test:8444";
const from = (url, origin) => new URL(url).origin === origin;
const GRANT = "0123456789abcdef0123456789abcdef";
const CHROME_WIN = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/131.0 Safari/537.36";

function makeNode(tag) {
  const node = {
    tagName: tag.toUpperCase(), id: "", textContent: "", className: "", hidden: false, type: "",
    style: { cssText: "" }, dataset: {}, attrs: {}, children: [], disabled: false, checked: false, value: "",
    classList: { removed: [], remove(name) { this.removed.push(name); } },
    setAttribute(k, v) { this.attrs[k] = String(v); },
    getAttribute(k) { return this.attrs[k] ?? null; },
    replaceChildren(...children) { this.children = children; },
    append(...items) { this.children.push(...items); },
    appendChild(child) { this.children.push(child); return child; },
  };
  return node;
}

function walk(node, visit) {
  visit(node);
  for (const child of node.children || []) walk(child, visit);
}

function text(node) {
  let out = "";
  walk(node, n => { out += " " + (n.textContent || ""); });
  return out;
}

function storage() {
  const data = new Map();
  return {
    getItem: k => (data.has(k) ? data.get(k) : null),
    setItem: (k, v) => data.set(k, String(v)),
    removeItem: k => data.delete(k),
  };
}

function json(status, body) {
  return { ok: status >= 200 && status < 300, status, json: async () => body };
}

function makeEnv({ origin = PAGE, search = "", userAgent = CHROME_WIN, respond, selectors = {} } = {}) {
  const body = makeNode("body");
  const listeners = {};
  const calls = [];
  const posted = [];
  const copied = [];
  const doc = {
    body,
    createElement: makeNode,
    getElementById(id) {
      let found = null;
      walk(body, n => { if (!found && n.id === id) found = n; });
      return found;
    },
    querySelector: sel => selectors[sel] || null,
  };
  const popup = { closed: false, location: { href: "about:blank" }, close() { this.closed = true; } };
  const win = {
    location: { origin, search, reload() { win.reloaded = true; } },
    localStorage: storage(), sessionStorage: storage(),
    addEventListener(type, fn) { listeners[type] = fn; },
    dispatchEvent(event) { win.events.push(event.type); },
    CustomEvent: function CustomEvent(type, init) { this.type = type; this.detail = init?.detail; },
    events: [],
    open() { return win.popupBlocked ? null : popup; },
    opener: { postMessage(message, target) { posted.push({ message, target }); } },
    close() { win.closed = true; },
  };
  const navigator = { userAgent, platform: "", clipboard: { writeText: async t => { copied.push(t); } } };
  const fetch = async (url, init = {}) => {
    calls.push({ url, init });
    return respond(url, init);
  };
  return { window: win, document: doc, fetch, routes: ROUTES, navigator, calls, posted, copied, popup, listeners, body };
}

test("OS detection picks the PowerShell or shell one-line command", () => {
  assert.equal(connect.detectOs({ userAgent: CHROME_WIN }), "windows");
  assert.equal(connect.detectOs({ userAgentData: { platform: "macOS" } }), "macos");
  assert.equal(connect.detectOs({ platform: "Linux x86_64" }), "linux");
  assert.equal(connect.detectOs({ userAgent: "Mozilla/5.0 (Linux; Android 15) Chrome/131" }), "mobile");
  assert.equal(connect.detectOs({}), "unknown");

  const windows = connect.bootstrapCommand("windows");
  assert.equal(windows.shell, "PowerShell");
  assert.match(windows.command, /^irm https:\/\/raw\.githubusercontent\.com\/AriJaeKim\/orbis\/main\/install\.ps1 \| iex; /);
  for (const os of ["macos", "linux", "unknown"]) {
    const unix = connect.bootstrapCommand(os);
    assert.match(unix.command, /^curl -fsSL https:\/\/raw\.githubusercontent\.com\/.+install\.sh \| sh && /);
    assert.match(unix.command, /fw-daemon" --run --web --port 39180$/);
    assert.ok(!unix.command.includes("\n"), "one line");
  }
  assert.equal(connect.bootstrapCommand("macos").shell, "Terminal");
});

test("browser permission recovery names the Chrome, Edge and Brave fixes", () => {
  assert.equal(connect.detectBrowser({ userAgent: CHROME_WIN }), "chrome");
  assert.equal(connect.detectBrowser({ userAgent: CHROME_WIN + " Edg/131.0" }), "edge");
  assert.equal(connect.detectBrowser({ userAgent: CHROME_WIN, brave: {} }), "brave");
  assert.equal(connect.detectBrowser({ userAgent: "Mozilla/5.0 Gecko/20100101 Firefox/133.0" }), "firefox");

  const ids = browser => connect.recoverySteps(browser).map(step => step.id);
  assert.deepEqual(ids("chrome"), ["apps-on-device", "popup"]);
  assert.deepEqual(ids("edge"), ["apps-on-device", "popup"]);
  assert.deepEqual(ids("brave"), ["brave-shields", "popup"]);
  assert.deepEqual(ids("unknown"), ["local-network", "popup"]);
  assert.match(connect.recoverySteps("chrome")[0].text, /"Apps on device" to Allow/);
  assert.match(connect.recoverySteps("edge")[0].title, /^Edge/);
  assert.match(connect.recoverySteps("brave")[0].text, /Shields.*localhost JavaScript and cookies/);
  assert.match(connect.recoverySteps("brave")[1].text, /pop-ups/);
});

test("the page origin is checked before saved overrides or the hosted fallback", () => {
  const win = (origin, saved) => ({
    location: { origin }, localStorage: { getItem: () => saved || null },
  });
  assert.equal(connect.daemonBase(win("http://127.0.0.1:8447")), "http://127.0.0.1:8447");
  assert.equal(connect.daemonBase(win("http://localhost:39280")), "http://localhost:39280");
  assert.equal(connect.daemonBase(win(REMOTE, DAEMON)), REMOTE);
  assert.equal(connect.daemonBase(win(PAGE), true), connect.DEFAULT_DAEMON_BASE);
  assert.equal(connect.daemonBase(win(PAGE, "http://127.0.0.1:39280/x"), true), "http://127.0.0.1:39280");
  assert.equal(connect.daemonBase(win(PAGE, "javascript:alert(1)"), true), connect.DEFAULT_DAEMON_BASE);
});

test("Dismiss hides Connect through login updates until explicit reconnect", async () => {
  const env = makeEnv({ origin: REMOTE, respond: () => json(200, { enabled: false }) });
  const controller = connect.createController(env);
  controller.requireLogin(false);
  const panel = env.document.getElementById("fwConnectPanel");
  assert.equal(panel.hidden, false);
  env.document.getElementById("fwConnectDismiss").onclick();
  assert.equal(panel.hidden, true);
  controller.requireLogin(true);
  assert.equal(panel.hidden, true);
  assert.equal(controller.needsLogin(), true);
  await controller.connect();
  assert.equal(panel.hidden, false);
});

test("a remote host with Login off never probes the viewer or suggests a local install", async () => {
  const env = makeEnv({
    origin: REMOTE,
    respond(url) {
      if (url === REMOTE + ROUTES.getAuthStatus) return json(200, { enabled: false });
      if (from(url, REMOTE)) return json(401, { error: { code: "unauthorized" } });
      throw new TypeError("Failed to fetch");
    },
  });
  const controller = connect.createController(env);
  await controller.start();
  const panel = env.document.getElementById("fwConnectPanel");
  assert.doesNotMatch(text(panel), /isn't running|install\.ps1/);
  assert.equal(controller.base(), REMOTE);
  assert.ok(env.calls.every(c => new URL(c.url).origin === REMOTE));
  assert.match(text(panel), /office\.example\.test/);
  assert.match(text(panel), /Enable Login/);
});

test("unreachable daemon shows Browser first, Copy, Connect retry and recovery help", async () => {
  let up = false;
  const env = makeEnv({
    origin: "http://127.0.0.1:39180",
    respond: () => { if (!up) throw new TypeError("Failed to fetch"); return json(200, {}); },
  });
  const controller = connect.createController(env);
  await controller.start();
  assert.equal(controller.state.status, "unreachable");
  const panel = env.document.getElementById("fwConnectPanel");
  assert.equal(panel.hidden, false);
  assert.match(text(panel), /Orbis isn't running on this computer yet/);
  assert.match(text(panel), /Apps on device/);
  assert.equal(env.document.getElementById("fwConnectCommandText"), null, "command starts collapsed");
  assert.equal(env.document.getElementById("fwConnectRemember"), null, "no pairing on the daemon's own page");

  env.document.getElementById("fwSetupTab1").onclick();
  const command = env.document.getElementById("fwConnectCommandText");
  assert.equal(command.textContent, connect.bootstrapCommand("windows").command);
  assert.match(text(panel), /Open PowerShell/);
  await env.document.getElementById("fwConnectCopyBtn").onclick();
  assert.deepEqual(env.copied, [command.textContent]);
  assert.equal(env.document.getElementById("fwConnectCopyBtn").textContent, "Copied");

  await env.document.getElementById("fwConnectBtn").onclick();
  assert.equal(controller.state.status, "unreachable", "retry while still down keeps the panel");
  up = true;
  await env.document.getElementById("fwConnectBtn").onclick();
  assert.equal(controller.state.status, "connected");
  assert.equal(env.document.getElementById("fwConnectPanel").hidden, true);
  assert.equal(env.window.reloaded, true);
  assert.equal(env.calls[0].init.mode, "same-origin");
});

test("pairing: Connect, pending prompt with the exact origin, remember, then Disconnect", async () => {
  const env = makeEnv({
    respond: (url, init) => {
      if (from(url, PAGE)) return json(404, {});
      if (url === DAEMON + ROUTES.postPairingBegin) {
        const sent = JSON.parse(init.body);
        return json(200, { grant_id: GRANT, origin: sent.origin, remember: sent.remember, expires_at: 1 });
      }
      return json(200, { disconnected: true });
    },
  });
  const controller = connect.createController(env);
  await controller.start();
  assert.equal(controller.state.status, "needs-pairing");
  assert.equal(env.calls[0].init.mode, "same-origin");
  const probe = env.calls.find(c => c.url === DAEMON + ROUTES.getHealth);
  assert.equal(probe.init.mode, "no-cors", "cross-origin reachability probe");
  assert.equal(probe.init.credentials, "omit");

  const remember = env.document.getElementById("fwConnectRemember");
  remember.checked = true;
  remember.onchange();
  await env.document.getElementById("fwConnectBtn").onclick();
  const begin = env.calls.find(call => call.url.endsWith(ROUTES.postPairingBegin));
  assert.deepEqual(JSON.parse(begin.init.body), { origin: PAGE, remember: true });
  assert.equal(begin.init.credentials, undefined, "begin never sends cookies");
  assert.equal(controller.state.status, "pending");
  assert.equal(env.document.getElementById("fwConnectOrigin").textContent, "Requesting page: " + PAGE);
  assert.equal(env.popup.location.href, DAEMON + "/?pair=" + GRANT);

  const approved = { type: connect.APPROVED_MESSAGE, grant_id: GRANT, token: "tok-1", session_id: "s1", remembered: true };
  env.listeners.message({ origin: "https://evil.example.test", data: approved });
  env.listeners.message({ origin: DAEMON, data: { ...approved, grant_id: "f".repeat(32) } });
  assert.equal(controller.state.status, "pending", "wrong sender or wrong grant is ignored");
  env.listeners.message({ origin: DAEMON, data: approved });
  assert.equal(controller.state.status, "connected");
  assert.deepEqual(controller.authHeaders(), { Authorization: "Bearer tok-1" });
  assert.ok(env.window.localStorage.getItem(connect.TOKEN_KEY), "remembered token survives a restart");
  assert.equal(env.window.sessionStorage.getItem(connect.TOKEN_KEY), null);
  assert.deepEqual(env.window.events, ["fw:pairing-connected"]);

  assert.equal(await controller.disconnect(), true);
  const bye = env.calls.at(-1);
  assert.equal(bye.url, DAEMON + ROUTES.postPairingDisconnect);
  assert.equal(bye.init.headers.Authorization, "Bearer tok-1");
  assert.deepEqual(controller.authHeaders(), {});
  assert.equal(env.window.localStorage.getItem(connect.TOKEN_KEY), null);
  assert.equal(controller.state.status, "needs-pairing");
});

test("pairing: session-only token, blocked pop-up hint, refusal and denial", async () => {
  let beginStatus = 200;
  const env = makeEnv({
    respond: url => {
      if (from(url, PAGE)) return json(404, {});
      if (!url.endsWith(ROUTES.postPairingBegin)) return json(200, {});
      return beginStatus === 200 ? json(200, { grant_id: GRANT, origin: PAGE, remember: false, expires_at: 1 })
        : json(beginStatus, { error: { code: "too_many_pending_pairings" } });
    },
  });
  const controller = connect.createController(env);
  await controller.start();

  env.window.popupBlocked = true;
  await controller.connect();
  assert.equal(controller.state.status, "pending");
  assert.match(env.document.getElementById("fwConnectError").textContent, /Allow pop-ups/);

  env.window.popupBlocked = false;
  env.listeners.message({ origin: DAEMON, data: { type: connect.DENIED_MESSAGE, grant_id: GRANT } });
  assert.equal(controller.state.status, "needs-pairing");
  assert.match(controller.state.error, /not approved/);

  beginStatus = 429;
  await controller.connect();
  assert.match(controller.state.error, /Too many pages are waiting/);
  assert.equal(env.popup.closed, true);

  beginStatus = 200;
  await controller.connect();
  const token = { type: connect.APPROVED_MESSAGE, grant_id: GRANT, token: "tok-2", session_id: "s2", remembered: false };
  env.listeners.message({ origin: DAEMON, data: token });
  assert.ok(env.window.sessionStorage.getItem(connect.TOKEN_KEY));
  assert.equal(env.window.localStorage.getItem(connect.TOKEN_KEY), null, "session token is not kept on disk");
});

const OWN = { session_id: "s-old", origin: PAGE, remembered: false, created_at: 1, expires_at: null };

function savedPairing(env, { remembered = false, token = "tok-old" } = {}) {
  const record = { base: DAEMON, token, session_id: "s-old", remembered, expires_at: Date.now() / 1000 + 3600 };
  const store = remembered ? env.window.localStorage : env.window.sessionStorage;
  store.setItem(connect.TOKEN_KEY, JSON.stringify(record));
}

test("a saved pairing is checked with the daemon before the page reports connected", async () => {
  const env = makeEnv({ respond: url => from(url, PAGE) ? json(404, {}) : json(200, { sessions: [OWN], pending: [] }) });
  savedPairing(env);
  const controller = connect.createController(env);
  await controller.start();
  assert.equal(controller.state.status, "connected");
  const checked = env.calls.find(c => c.url === DAEMON + ROUTES.getPairingSessions);
  assert.equal(checked.init.headers.Authorization, "Bearer tok-old");
  assert.equal(checked.init.mode, "cors");
  assert.equal(checked.init.credentials, "omit");
});

test("a pairing dropped by a daemon restart asks to reconnect and keeps the remember choice", async () => {
  for (const [status, remembered] of [[401, false], [401, true], [403, false]]) {
    const env = makeEnv({
      respond: (url, init) => {
        if (from(url, PAGE)) return json(404, {});
        if (url.endsWith(ROUTES.getPairingSessions)) return json(status, { error: { code: "unauthorized" } });
        if (url.endsWith(ROUTES.postPairingBegin)) {
          return json(200, { grant_id: GRANT, origin: PAGE, remember: JSON.parse(init.body).remember, expires_at: 1 });
        }
        return json(200, {});
      },
    });
    savedPairing(env, { remembered });
    const controller = connect.createController(env);
    await controller.start();
    assert.equal(controller.state.status, "needs-pairing");
    assert.deepEqual(controller.authHeaders(), {}, "the refused token is removed");
    assert.ok(env.document.getElementById("fwConnectBtn"), "the page offers Connect");
    await controller.connect();
    const begin = env.calls.find(c => c.url.endsWith(ROUTES.postPairingBegin));
    assert.equal(JSON.parse(begin.init.body).remember, remembered);
  }
});

test("an outage during the pairing check keeps the saved token", async () => {
  let phase = "error";
  let health = 0;
  const env = makeEnv({
    respond: url => {
      if (from(url, PAGE)) return json(404, {});
      if (url.endsWith(ROUTES.getPairingSessions)) {
        if (phase === "up") return json(200, { sessions: [OWN], pending: [] });
        if (phase === "error") return json(503, {});
        throw new TypeError("Failed to fetch");
      }
      if (url.endsWith(ROUTES.getHealth) && phase === "drops" && ++health > 1) throw new TypeError("Failed to fetch");
      return json(200, {});
    },
  });
  savedPairing(env);
  const controller = connect.createController(env);
  await controller.start();
  assert.equal(controller.state.status, "unreachable");
  phase = "drops";
  await controller.connect();
  assert.equal(controller.state.status, "unreachable");
  assert.deepEqual(controller.authHeaders(), { Authorization: "Bearer tok-old" });
  phase = "up";
  await controller.connect();
  assert.equal(controller.state.status, "connected", "no new approval was needed");
  assert.equal(env.calls.some(c => c.url.endsWith(ROUTES.postPairingBegin)), false);
});

test("a session check without a usable answer stays undecided and keeps the token", async () => {
  const html = { ok: true, status: 200, json: async () => { throw new SyntaxError("Unexpected token <"); } };
  const timeout = init => new Promise((_, reject) => init.signal.addEventListener("abort", () => reject(init.signal.reason)));
  const listing = sessions => () => json(200, { sessions, pending: [] });
  for (const [name, answer] of [
    ["an HTML page", () => html],
    ["a JSON body without sessions", () => json(200, { ok: true })],
    ["an empty list", listing([])],
    ["another session", listing([{ ...OWN, session_id: "s-other" }])],
    ["an expired session", listing([{ ...OWN, expires_at: 2 }])],
    ["a zero expiry", listing([{ ...OWN, expires_at: 0 }])],
    ["a timeout", timeout],
    // Daemons before 0.9 hide a refusal behind CORS.
    ["a network error", () => { throw new TypeError("Failed to fetch"); }],
  ]) {
    let live = false;
    const env = makeEnv({
      respond: (url, init) => {
        if (from(url, PAGE)) return json(404, {});
        if (url.endsWith(ROUTES.postPairingBegin)) return json(200, { grant_id: GRANT, origin: PAGE, expires_at: 1 });
        if (!url.endsWith(ROUTES.getPairingSessions)) return json(200, {});
        return live ? json(200, { sessions: [OWN], pending: [] }) : answer(init);
      },
    });
    savedPairing(env, { remembered: true });
    const controller = connect.createController(env);
    await controller.start();
    assert.equal(controller.state.status, "pairing-unknown", name);
    assert.deepEqual(controller.authHeaders(), { Authorization: "Bearer tok-old" }, name);

    // Connect asks for a new approval and Check again only repeats the check.
    await env.document.getElementById("fwConnectBtn").onclick();
    assert.equal(controller.state.status, "pending", name);
    const begin = env.calls.filter(c => c.url.endsWith(ROUTES.postPairingBegin));
    assert.deepEqual(begin.map(c => JSON.parse(c.init.body).remember), [true], name);
    controller.state.status = "pairing-unknown";
    controller.render();
    live = true;
    await env.document.getElementById("fwConnectRetry").onclick();
    assert.equal(controller.state.status, "connected", name);
    assert.equal(env.calls.filter(c => c.url.endsWith(ROUTES.postPairingBegin)).length, 1, name);
  }
});

test("approval prompt shows the exact origin and sends the token only to it", async () => {
  assert.equal(approval.grantIdFromSearch("?pair=" + GRANT), GRANT);
  assert.equal(approval.grantIdFromSearch("?pair=<script>"), "");
  const env = makeEnv({
    origin: DAEMON, search: "?pair=" + GRANT,
    respond: (url, init) => {
      if (url === ROUTES.getPairingSessions) {
        return json(200, { sessions: [], pending: [{ grant_id: GRANT, origin: PAGE, remember: true, expires_at: 9 }] });
      }
      assert.equal(url, ROUTES.postPairingApprove);
      assert.deepEqual(JSON.parse(init.body), { grant_id: GRANT, remember: false });
      return json(200, { token: "tok-3", session_id: "s3", origin: PAGE, remembered: false, expires_at: 77 });
    },
  });
  const controller = approval.createController(env);
  await controller.showPrompt();
  assert.equal(env.document.getElementById("fwPairingPromptOrigin").textContent, PAGE);
  const remember = env.document.getElementById("fwPairingPromptRemember");
  assert.equal(remember.checked, true, "starts from what the page asked for");
  remember.checked = false;
  await env.document.getElementById("fwPairingApproveBtn").onclick();
  assert.deepEqual(env.posted, [{
    target: PAGE,
    message: {
      type: approval.APPROVED_MESSAGE, grant_id: GRANT, token: "tok-3", session_id: "s3",
      remembered: false, expires_at: 77,
    },
  }]);
  assert.match(env.document.getElementById("fwPairingPromptStatus").textContent, /^Connected/);
  assert.equal(env.window.closed, true);

  const stale = makeEnv({
    origin: DAEMON, search: "?pair=" + GRANT, respond: () => json(200, { sessions: [], pending: [] }),
  });
  await approval.createController(stale).showPrompt();
  assert.match(stale.document.getElementById("fwPairingPromptStatus").textContent, /expired or was already answered/);
  assert.equal(stale.document.getElementById("fwPairingApproveBtn"), null);
});

test("Settings lists paired phones and Disconnect ends one phone's key", async () => {
  const nowS = Math.floor(Date.now() / 1000);
  const day = 86400;
  let devices = [
    { device_id: "d1", name: "Pixel 9", created_at: 1, last_used_at: nowS - 3 * day, expires_at: nowS + 87 * day },
    { device_id: "d2", name: "<b>Phone</b>", created_at: 1, last_used_at: nowS, expires_at: nowS + 90 * day },
    { device_id: "d3", name: "Old", created_at: 1, last_used_at: nowS, expires_at: nowS + 30 * day, fixed_expiry: true },
  ];
  const sent = [];
  const page = makeNode("div");
  page.id = "settingsPageEngine";
  const env = makeEnv({
    origin: DAEMON,
    respond: (url, init) => {
      if (url !== ROUTES.postPairingDisconnect) return json(200, { sessions: [], pending: [], devices });
      sent.push(JSON.parse(init.body));
      devices = devices.filter(d => d.device_id !== sent.at(-1).session_id);
      return json(200, { disconnected: true });
    },
  });
  env.body.appendChild(page);
  const controller = approval.createController(env);
  controller.mountCard();
  await controller.refreshCard();
  const list = env.document.getElementById("fwPairedBrowsersList");
  assert.equal(env.document.getElementById("fwPairedBrowsersBadge").textContent, "3");
  assert.match(text(list.children[2]), /Old.*ends in 30 d(?! unless used)/s);
  assert.match(text(list.children[0]), /Pixel 9.*used 3 d ago.*ends in 87 d unless used/s);
  assert.match(text(list.children[1]), /<b>Phone<\/b>.*used today/s);
  let disconnect = null;
  walk(list.children[0], n => { if (n.tagName === "BUTTON") disconnect = n; });
  await disconnect.onclick();
  assert.deepEqual(sent, [{ session_id: "d1" }]);
  assert.deepEqual(list.children.map(row => row.dataset.sessionId), ["d2", "d3"]);
});

test("Settings lists connected browsers without tokens and Disconnect revokes one", async () => {
  let sessions = [
    { session_id: "s1", origin: PAGE, remembered: true, created_at: 1, expires_at: null },
    { session_id: "s2", origin: "http://localhost:5173", remembered: false, created_at: 1, expires_at: 2 },
  ];
  const page = makeNode("div");
  page.id = "settingsPageEngine";
  const env = makeEnv({
    origin: DAEMON,
    respond: (url, init) => {
      if (url === ROUTES.postPairingDisconnect) {
        const gone = JSON.parse(init.body).session_id;
        sessions = sessions.filter(s => s.session_id !== gone);
        return json(200, { disconnected: true });
      }
      return json(200, { sessions, pending: [] });
    },
  });
  env.body.appendChild(page);
  const controller = approval.createController(env);
  controller.mountCard();
  await controller.refreshCard();
  const list = env.document.getElementById("fwPairedBrowsersList");
  assert.equal(env.document.getElementById("fwPairedBrowsersBadge").textContent, "2");
  assert.deepEqual(list.children.map(row => row.dataset.sessionId), ["s1", "s2"]);
  assert.match(text(list.children[0]), /Remembered/);
  assert.match(text(list.children[1]), /This session only/);

  let disconnect = null;
  walk(list.children[0], n => { if (n.tagName === "BUTTON") disconnect = n; });
  assert.equal(disconnect.textContent, "Disconnect");
  await disconnect.onclick();
  assert.deepEqual(list.children.map(row => row.dataset.sessionId), ["s2"]);
  assert.equal(env.document.getElementById("fwPairedBrowsersBadge").textContent, "1");

  sessions = [];
  await controller.refreshCard();
  assert.match(text(list), /No pages or phones are connected/);

  const locked = makeEnv({ origin: DAEMON, respond: () => json(401, { error: { code: "unauthorized" } }) });
  const lockedPage = makeNode("div");
  lockedPage.id = "settingsPageEngine";
  locked.body.appendChild(lockedPage);
  const lockedController = approval.createController(locked);
  lockedController.mountCard();
  await lockedController.refreshCard();
  assert.equal(locked.document.getElementById("fwPairedBrowsersBadge").textContent, "unknown");
});

test("Check this computer reads /v1/doctor and reports unknown, never zero", async () => {
  const doctor = {
    schema_version: 1, os: "windows",
    daemon: { status: "connected", version: "0.4.0", environment: "dev", snapshot: "ready" },
    provider_clis: [
      { id: "claude", label: "Claude Code", status: "found" },
      { id: "codex", label: "Codex", status: "missing" },
      { id: "gemini", label: "Gemini", status: "unknown" },
    ],
    memory: { status: "ok", total_bytes: 32 * 1024 ** 3, available_bytes: 8 * 1024 ** 3, used_percent: 75 },
    disk: { status: "unknown", total_bytes: null, available_bytes: null, used_percent: null },
  };
  const value = (rows, id) => rows.find(row => row.id === id).value;
  const body = makeNode("div");
  const env = makeEnv({
    origin: DAEMON, selectors: { ".onboarding-body": body },
    respond: url => (url === ROUTES.getDoctor ? json(200, doctor) : json(200, { projects: [], roots: [] })),
  });
  env.body.appendChild(body);
  const controller = cards.createController(env);
  assert.equal(controller.mountIntoDom(), true);
  const rows = await controller.checkComputer();
  assert.equal(value(rows, "daemon"), "connected · v0.4.0");
  assert.equal(value(rows, "cli-claude"), "installed");
  assert.equal(value(rows, "cli-codex"), "not installed");
  assert.equal(value(rows, "cli-gemini"), "unknown");
  assert.equal(value(rows, "memory"), "ok · 8.0 GB free of 32.0 GB");
  assert.equal(value(rows, "disk"), "unknown");
  const shown = env.document.getElementById("fwCheckComputerRows").children;
  assert.deepEqual(shown.map(row => row.dataset.check), rows.map(row => row.id));
  assert.match(text(env.document.getElementById("fwCheckComputerCard")), /Check this computer/);

  const locked = cards.readinessRows(null, "locked");
  assert.match(value(locked, "daemon"), /^connected · sign in/);
  const down = cards.readinessRows(null, "unreachable");
  assert.equal(value(down, "daemon"), "not reachable");
  for (const id of ["cli-claude", "cli-codex", "cli-gemini", "memory", "disk"]) {
    assert.equal(value(down, id), "unknown");
    assert.equal(value(locked, id), "unknown");
  }
  assert.equal(cards.gib(null), "unknown");
  assert.equal(cards.gib(undefined), "unknown");
});

test("Pick a project folder & start creates the project and opens its live thread", async () => {
  const body = makeNode("div");
  const backdrop = makeNode("div");
  backdrop.id = "onboardingBackdrop";
  const env = makeEnv({
    origin: DAEMON, selectors: { ".onboarding-body": body },
    respond: url => (url === ROUTES.getProjects
      ? json(200, { projects: [], roots: ["C:/code/shop", "C:/code/blog"] }) : json(401, null)),
  });
  env.body.append(body, backdrop);
  const created = [];
  const opened = [];
  env.window.FW_PROJECTS_API = {
    addProject: async raw => { created.push(raw); return { id: "proj-1", mainThreadId: "thread-1", ...raw }; },
    open: id => opened.push("project:" + id),
  };
  env.window.__fwLoadChatThread = id => opened.push("thread:" + id);
  const controller = cards.createController(env);
  controller.mountIntoDom();
  assert.deepEqual(await controller.loadFolders(), ["C:/code/shop", "C:/code/blog"]);
  const select = env.document.getElementById("fwFirstProjectFolder");
  assert.equal(select.value, "C:/code/shop");
  assert.match(text(env.document.getElementById("fwFirstProjectCard")), /Pick a project folder & start/);
  select.value = "C:/code/blog";
  await env.document.getElementById("fwFirstProjectStartBtn").onclick();
  assert.equal(created[0].workspace, "C:/code/blog");
  assert.equal(created[0].name, "blog");
  assert.deepEqual(opened, ["thread:thread-1"]);
  assert.deepEqual(backdrop.classList.removed, ["is-open"]);

  env.window.FW_PROJECTS_API.addProject = async () => { throw new Error("daemon said no"); };
  assert.equal(await controller.startProject(), null);
  assert.match(env.document.getElementById("fwFirstProjectNote").textContent, /daemon said no/);
});

test("cross-origin paired mode disables first-project Start and explains read-only scope", async () => {
  const body = makeNode("div");
  const env = makeEnv({
    origin: PAGE, selectors: { ".onboarding-body": body },
    respond: url => (url === DAEMON + ROUTES.getProjects
      ? json(200, { projects: [], roots: ["C:/code/shop"] }) : json(200, {})),
  });
  env.body.appendChild(body);
  env.window.fwPairing = {
    crossOrigin: () => true,
    base: () => DAEMON,
    authHeaders: () => ({ Authorization: "Bearer tok-1" }),
  };
  let added = false;
  env.window.FW_PROJECTS_API = {
    addProject: async () => { added = true; return { id: "proj-1" }; },
  };
  const controller = cards.createController(env);
  controller.mountIntoDom();
  const startBtn = env.document.getElementById("fwFirstProjectStartBtn");
  assert.equal(startBtn.disabled, true);
  assert.deepEqual(await controller.loadFolders(), ["C:/code/shop"]);
  assert.equal(startBtn.disabled, true);
  assert.match(env.document.getElementById("fwFirstProjectNote").textContent, /read-only/i);
  assert.match(env.document.getElementById("fwFirstProjectNote").textContent, new RegExp(DAEMON.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")));
  assert.equal(await controller.startProject(), null);
  assert.equal(added, false);
});

test("new helpers are loaded by the page and never hard-code a /v1 route", () => {
  const html = require("./support/web_page.cjs").dashboardPage();
  for (const name of ["connect_onboarding", "pairing_approval", "onboarding_cards"]) {
    assert.ok(html.includes('<script src="/assets/' + name + '.js" defer></script>'), name + " script tag");
    const source = fs.readFileSync("web/assets/" + name + ".js", "utf8");
    const code = source.replace(/\/\*[\s\S]*?\*\//g, "");
    assert.ok(!/["'`]\/v1\//.test(code), name + " must route through V1_ROUTES");
    assert.match(source, /import\("\.\/generated\/v1-routes\.js"\)/);
  }
});
