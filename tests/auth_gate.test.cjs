const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

const SOURCE = fs.readFileSync(require.resolve("../web/auth_gate.js"), "utf8");
const OVERLAY_ID = "fwAuthLoginOverlay";
const LOGOUT_BTN_ID = "fwAuthLogoutBtn";
const LOGOUT_STATUS_ID = "fwAuthLogoutStatus";

class Node {
  constructor(tag) {
    Object.assign(this, { tag, id: "", style: {}, children: [], parent: null, listeners: {}, attrs: {} });
  }
  append(...nodes) {
    for (const node of nodes) this.insertBefore(node, null);
  }
  insertBefore(node, before) {
    if (typeof node !== "object") return;
    node.parent = this;
    const at = before ? this.children.indexOf(before) : -1;
    this.children.splice(at < 0 ? this.children.length : at, 0, node);
  }
  remove() {
    if (this.parent) this.parent.children = this.parent.children.filter(child => child !== this);
    this.parent = null;
  }
  setAttribute(name, value) { this.attrs[name] = value; }
  addEventListener(type, fn) { (this.listeners[type] ||= []).push(fn); }
  click() { return Promise.all((this.listeners.click || []).map(fn => fn({ preventDefault() {} }))); }
  focus() {}
  querySelector(selector) { return selector.startsWith("#") ? find(this, n => n.id === selector.slice(1)) : null; }
}

function find(root, pred) {
  if (pred(root)) return root;
  for (const child of root.children) {
    const hit = find(child, pred);
    if (hit) return hit;
  }
  return null;
}

// Mounts auth_gate.js against a fake settings-sheet head and a scripted /v1/auth/* backend.
async function mountGate(handler) {
  const body = new Node("body");
  const actions = new Node("div");
  const expand = Object.assign(new Node("button"), { id: "fwSettingsExpandBtn" });
  const close = Object.assign(new Node("button"), { id: "closeSettingsBtn" });
  actions.append(expand, close);
  body.append(actions);
  const calls = [];
  const events = [];
  const document = {
    body,
    readyState: "complete",
    createElement: tag => new Node(tag),
    getElementById: id => find(body, n => n.id === id),
    querySelector: selector =>
      selector === "#settingsSheetHead .fw-settings-head-actions" ? actions : null,
    addEventListener() {},
  };
  const fetch = async (url, opts = {}) => {
    calls.push({ url, ...opts });
    const res = await handler(url, opts);
    return { ok: res.status < 400, status: res.status, json: async () => res.body };
  };
  const win = {
    document,
    fetch,
    location: { reload() {} },
    CustomEvent: class { constructor(type) { this.type = type; } },
    dispatchEvent: event => events.push(event.type),
  };
  win.window = win;
  vm.runInNewContext(SOURCE, win, {
    filename: require.resolve("../web/auth_gate.js"),
    importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER,
  });
  await new Promise(resolve => setImmediate(resolve));
  const byId = id => document.getElementById(id);
  return { win, calls, events, actions, close, byId };
}

const authed = { status: 200, body: { enabled: true, authenticated: true, lockout_remaining_s: 0 } };

test("signed-in sessions get a Sign out control that ends the session and re-shows the gate", async () => {
  const gate = await mountGate(url => (url === "/v1/auth/logout"
    ? { status: 200, body: { authenticated: false } } : authed));
  const btn = gate.byId(LOGOUT_BTN_ID);
  assert.equal(btn.textContent, "Sign out");
  assert.equal(btn.className, "keycap-btn");
  assert.equal(btn.type, "button");
  assert.equal(gate.actions.children.at(-1), gate.close, "Sign out sits before the close button");
  assert.equal(gate.byId(OVERLAY_ID), null);

  await btn.click();
  await gate.win.__fwAuthLogout();
  await new Promise(resolve => setImmediate(resolve));
  const call = gate.calls.at(-1);
  assert.deepEqual(call, { url: "/v1/auth/logout", method: "POST", credentials: "same-origin", cache: "no-store" });
  assert.ok(gate.byId(OVERLAY_ID), "login gate is shown again");
  assert.equal(gate.byId(LOGOUT_BTN_ID), null, "signed-in controls are removed");
  assert.equal(gate.byId(LOGOUT_STATUS_ID), null);
  assert.deepEqual(gate.events, ["fw:auth-logout"]);
  assert.equal(find(gate.byId(OVERLAY_ID), n => n.tag === "h2").textContent, "Sign in to Orbis");
});

test("failed sign-out surfaces a retryable error and keeps the session UI", async () => {
  const outcomes = [{ status: 503, body: {} }, "network", { status: 409, body: {} }, { status: 200, body: {} }];
  let release;
  const gate = await mountGate(async url => {
    if (url !== "/v1/auth/logout") return authed;
    const next = outcomes.shift();
    if (next === "network") throw new TypeError("Failed to fetch");
    if (next.status === 200) await new Promise(resolve => { release = resolve; });
    return next;
  });
  const btn = () => gate.byId(LOGOUT_BTN_ID);
  const status = () => gate.byId(LOGOUT_STATUS_ID);
  assert.equal(status().attrs.role, "alert");
  for (const expected of [
    "Sign-out failed (503). Try again.",
    "Could not reach Orbis daemon.",
    "Sign-in is not enabled on this daemon.",
  ]) {
    assert.equal(await gate.win.__fwAuthLogout(), false);
    assert.equal(status().textContent, expected);
    assert.equal(btn().disabled, false);
    assert.equal(btn().textContent, "Sign out");
    assert.equal(gate.byId(OVERLAY_ID), null, "no gate while the session is still live");
  }
  assert.deepEqual(gate.events, []);

  const first = gate.win.__fwAuthLogout();
  const second = gate.win.__fwAuthLogout();
  assert.equal(first, second, "concurrent sign-outs share one request");
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(btn().disabled, true);
  assert.equal(btn().textContent, "Signing out...");
  assert.equal(status().textContent, "");
  release();
  assert.equal(await first, true);
  assert.equal(gate.calls.filter(call => call.url === "/v1/auth/logout").length, 4);
  assert.ok(gate.byId(OVERLAY_ID));
});

test("signed-out and auth-disabled daemons never mount the Sign out control", async () => {
  const signedOut = await mountGate(() => ({ status: 200, body: { enabled: true, authenticated: false } }));
  assert.ok(signedOut.byId(OVERLAY_ID));
  assert.equal(signedOut.byId(LOGOUT_BTN_ID), null);
  const disabled = await mountGate(() => ({ status: 200, body: { enabled: false, authenticated: false } }));
  assert.equal(disabled.byId(OVERLAY_ID), null);
  assert.equal(disabled.byId(LOGOUT_BTN_ID), null);
});
