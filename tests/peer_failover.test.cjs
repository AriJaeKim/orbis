"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const fs = require("node:fs");
const connect = require("../web/assets/connect_onboarding.js");
const primary = "https://desk.tailnet.example:8444";
const other = "https://laptop.tailnet.example:8444";
const tick = () => new Promise(resolve => setImmediate(resolve));

function client(url = primary, respond = async () => ({ status: 200 })) {
  const storage = new Map(), probes = [], hops = [], elements = [], listeners = {};
  const node = () => ({
    style: {}, dataset: {}, children: [], setAttribute() {},
    append(...children) { this.children.push(...children); },
    replaceChildren(...children) { this.children = children; },
  });
  const doc = {
    getElementById: id => elements.find(element => element.id === id),
    createElement: node, body: { appendChild: element => elements.push(element) },
  };
  const win = {
    location: Object.assign(new URL(url), { assign: target => hops.push(target) }),
    history: { replaceState(_, __, path) { win.location = Object.assign(new URL(path, url),
      { assign: target => hops.push(target) }); } },
    navigator: {}, addEventListener() {},
    sessionStorage: {
      getItem: key => storage.get(key), setItem: (key, value) => storage.set(key, value),
      removeItem: key => storage.delete(key),
    },
    localStorage: { getItem: key => storage.get(key), setItem: (key, value) => storage.set(key, value) },
  };
  const context = vm.createContext(Object.assign(win, { URL, AbortController, setTimeout, clearTimeout }));
  const page = fs.readFileSync(require.resolve("../web/index.html"), "utf8");
  vm.runInContext(page.match(/<script id="fwServerOrigins">([\s\S]*?)<\/script>/)[1], context);
  for (const file of ["delegate_events", "peer_failover"]) {
    vm.runInContext(fs.readFileSync(require.resolve("../web/assets/" + file + ".js"), "utf8"), context);
  }
  const api = {
    status: async () => { throw Error("offline"); },
    health: (base, init) => {
      if (init.mode === "same-origin") throw Error("offline");
      probes.push({ base, init });
      return respond(base, init);
    },
    peers: async () => ({ ok: true, json: async () => ({ peers: [
      { node_id: "unavailable.test", port: 8444 },
      { node_id: "laptop.tailnet.example", port: 8444 },
    ] }) }),
  };
  win.fwPairing = connect.createController({ window: win, document: doc, api });
  class Source {
    constructor() { listeners.source = this; this.readyState = 0; }
    addEventListener(name, fn) { listeners[name] = fn; }
  }
  win.fwDelegateEvents.connect({ url: "/v1/events/stream", EventSource: Source, onChange() {} });
  return { win, storage, probes, hops, doc, listeners, controller: win.fwPairing, flow: win.fwPairing.failover };
}

test("remote-offline uses linked history in order, never carrying auth or document URLs", async () => {
  const c = client(primary + "/chat?private=secret#token", async base => ({ status: base === other ? 200 : 503 }));
  c.storage.set(connect.TOKEN_KEY, JSON.stringify({ base: primary, token: "secret" }));
  await c.flow.refresh();
  await c.controller.start();
  await tick();
  assert.equal(c.controller.state.status, "remote-offline");
  assert.deepEqual(c.probes.map(p => p.base), ["https://unavailable.test:8444", other]);
  for (const { init } of c.probes) {
    assert.equal(init.credentials, "omit");
    assert.equal(init.redirect, "error");
    assert.equal(init.referrerPolicy, "no-referrer");
    assert.equal(init.headers.Authorization, undefined);
    assert.equal(init.headers.Accept, "application/vnd.orbis.liveness+json");
    assert.ok(init.signal);
  }
  assert.deepEqual(c.hops, [other + "/#orbis-from=" + encodeURIComponent(primary)]);
});

test("daemon_draining skips invalid destinations, suppresses duplicate hops and bypasses primary probe", async () => {
  const c = client();
  const data = JSON.stringify({ type: "daemon_draining", peers: [
    primary, "http://remote.test", "javascript:alert(1)", "https://a:b@host", "https://host/?token=test", other,
  ] });
  c.listeners.daemon_draining({ data });
  c.listeners.daemon_draining({ data });
  await tick();
  assert.deepEqual(c.probes.map(p => p.base), [other]);
  assert.equal(c.hops.length, 1);
});

test("switch back requires a fresh 200, clears the fragment and uses a clean URL", async () => {
  let status = 503;
  const c = client(other + "/#orbis-from=" + encodeURIComponent(primary), async () => ({ status }));
  c.storage.set(connect.SERVER_URL_KEY, primary);
  c.flow.start();
  assert.equal(c.win.location.hash, "");
  const bar = c.doc.getElementById("fwPeerSwitch");
  const [label, back, dismiss] = bar.children;
  assert.equal(label.textContent, "Switched from desk.tailnet.example:8444 to laptop.tailnet.example:8444");
  assert.equal(back.textContent, "Switch back when online");
  await back.onclick();
  assert.deepEqual(c.hops, []);
  status = 200;
  await back.onclick();
  assert.deepEqual(c.hops, [primary + "/"]);
  dismiss.onclick();
  assert.equal(bar.hidden, true);
});

test("an unknown HTTPS origin cannot create or persist a switch-back action", () => {
  const c = client(other + "/#orbis-from=" + encodeURIComponent("https://unknown.example.com"));
  c.storage.set(connect.SERVER_URL_KEY, primary);
  c.flow.start();
  assert.equal(c.win.location.hash, "");
  assert.equal(c.doc.getElementById("fwPeerSwitch"), undefined);
  assert.equal(c.storage.has("fw_return_origin_v1"), false);
});

test("return action survives the login reload until dismissed", () => {
  const c = client(other + "/#orbis-from=" + encodeURIComponent(primary));
  c.flow.remember([{ node_id: "desk.tailnet.example", port: 8444 }]);
  c.flow.start();
  const afterLogin = client(other);
  afterLogin.win.sessionStorage = c.win.sessionStorage;
  afterLogin.flow.start();
  const bar = afterLogin.doc.getElementById("fwPeerSwitch");
  assert.ok(bar);
  bar.children[2].onclick();
  assert.equal(c.storage.has("fw_return_origin_v1"), false);
});

test("an SSE error checks the primary first and a saved loopback override can recover", async () => {
  let status = 200;
  const c = client(primary, async host => ({ status: host === primary ? status : 200 }));
  c.storage.set(connect.SERVER_URL_KEY, "http://127.0.0.1:39180");
  c.listeners.source.onerror();
  await tick();
  assert.equal(c.hops.length, 0);
  status = 503;
  await c.flow.check();
  assert.match(c.hops[0], /^http:\/\/127\.0\.0\.1:39180\//);
});

test("Android delegates drain handling without sending peer addresses to the native bridge", async () => {
  const c = client();
  const prompts = [];
  c.win.navigator.userAgent = "OrbisNativeFailover";
  c.win.prompt = (...args) => prompts.push(args);
  const native = c.win.fwPeerFailover.create({ win: c.win, doc: c.doc, enabled: () => true });
  await native.drain([other]);
  assert.deepEqual(prompts, [["FleetWatchAndroid.failover", "drain"]]);
  assert.equal(c.hops.length, 0);
});

test("a three-second timeout advances to the next peer and unlink clears cached origins", async () => {
  const c = client(primary, (base, init) => base === other ? { status: 200 } :
    new Promise((_, reject) => init.signal.addEventListener("abort", () => reject(Error("aborted")))));
  await c.flow.refresh();
  const delays = [];
  c.win.setTimeout = (callback, ms) => {
    delays.push(ms);
    queueMicrotask(callback);
  };
  await c.flow.offline();
  assert.deepEqual(delays, [3000, 3000]);
  assert.equal(c.hops.length, 1);
  c.flow.remember([]);
  assert.equal(c.storage.get("fw_linked_origins_v1"), "[]");
});

test("dismissing Connect cancels an outstanding navigation", async () => {
  let resolve;
  const c = client(primary, () => new Promise(done => { resolve = done; }));
  c.storage.set(connect.SERVER_URL_KEY, other);
  await c.controller.start();
  const panel = c.doc.getElementById("fwConnectPanel");
  panel.children[0].onclick();
  resolve({ status: 200 });
  await tick();
  assert.equal(panel.hidden, true);
  assert.equal(c.hops.length, 0);
});

test("eight distinct destinations maximum, no redirects, no forged banner markup", async () => {
  const c = client(primary + "/#orbis-from=" + encodeURIComponent("https://evil.test/<img>"),
    async () => ({ status: 200, redirected: true }));
  c.flow.start();
  assert.equal(c.doc.getElementById("fwPeerSwitch"), undefined);
  await c.flow.drain(Array.from({ length: 20 }, (_, i) => "https://peer" + i + ".test"));
  assert.equal(c.probes.length, 8);
  assert.equal(c.hops.length, 0);
});
