"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const ESTOP_SCRIPT = fs.readFileSync(
  path.join(__dirname, "../web/assets/estop_banner.js"),
  "utf8"
);
const DELEGATE_SCRIPT = fs.readFileSync(
  path.join(__dirname, "../web/assets/delegate_events.js"),
  "utf8"
);
const INDEX_HTML = require("./support/web_page.cjs").dashboardPage();

async function loadRoutes() {
  const mod = await import("../web/assets/generated/v1-routes.js");
  return mod.V1_ROUTES;
}

function makeFakeDom() {
  const byId = new Map();
  class FakeEl {
    constructor(tag) {
      this.tagName = tag.toUpperCase();
      this.children = [];
      this.listeners = new Map();
      this.attributes = new Map();
      this.style = { cssText: "", display: "" };
      this.className = "";
      this.textContent = "";
      this.value = "";
      this.hidden = false;
      this.disabled = false;
      this._id = "";
    }
    get id() { return this._id; }
    set id(v) {
      if (this._id) byId.delete(this._id);
      this._id = String(v || "");
      if (this._id) byId.set(this._id, this);
    }
    setAttribute(k, v) { this.attributes.set(k, String(v)); }
    getAttribute(k) { return this.attributes.get(k) ?? null; }
    addEventListener(type, fn) {
      const list = this.listeners.get(type) || [];
      list.push(fn);
      this.listeners.set(type, list);
    }
    click() {
      for (const fn of this.listeners.get("click") || []) fn();
    }
    append(...nodes) { this.children.push(...nodes); }
    prepend(...nodes) { this.children.unshift(...nodes); }
    remove() {
      if (this._id) byId.delete(this._id);
    }
  }
  const body = new FakeEl("body");
  const safety = new FakeEl("section");
  safety.id = "fleetSafetyProSection";
  body.append(safety);
  return {
    body,
    safety,
    byId,
    document: {
      body,
      readyState: "complete",
      createElement: (tag) => new FakeEl(tag),
      getElementById: (id) => byId.get(id) || null,
      addEventListener() {},
    },
  };
}

function loadEstopRuntime() {
  const sandbox = {
    __fwEstopNoAutoInit: true,
    AbortController,
    Date,
    setTimeout,
    clearTimeout,
    URL,
    Promise,
    Map,
    Set,
    Object,
    Array,
    String,
    Boolean,
    JSON,
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(sourceBlock("async function fwTimedRequest", "const HTTP_UNAUTHORIZED"), sandbox);
  vm.runInNewContext(DELEGATE_SCRIPT, sandbox);
  vm.runInNewContext(ESTOP_SCRIPT, sandbox);
  return sandbox;
}

function installPrivateFetch(sandbox, fetch, harnessBearer) {
  Object.assign(sandbox, {
    window: sandbox, location: { origin: "https://localhost" }, Headers, fetch, harnessBearer,
  });
  const start = INDEX_HTML.indexOf("function harnessHeaders()");
  const end = INDEX_HTML.indexOf("window.sendProjectPrompt", start);
  assert.ok(start >= 0 && end > start);
  vm.runInNewContext(INDEX_HTML.slice(start, end), sandbox);
}

const jsonRes = (status, body) => ({
  ok: status >= 200 && status < 300,
  status,
  json: async () => body,
});
const flush = () => new Promise((r) => setImmediate(r));

test("estop_banner.js uses V1_ROUTES exclusively and is wired into web/index.html", () => {
  assert.doesNotMatch(ESTOP_SCRIPT, /["'`]\/v1\//, "estop_banner.js must not hardcode /v1/ paths");
  assert.match(INDEX_HTML, /<script defer src="assets\/estop_banner\.js"><\/script>/);
  assert.match(INDEX_HTML, /onLocalReading/);
  assert.match(INDEX_HTML, /fwEstopBanner/);
});

test("SSE local_reading_updated estop_changed triggers fail-closed refresh and clears only on confirmed GET", async () => {
  const routes = await loadRoutes();
  const sandbox = loadEstopRuntime();
  const dom = makeFakeDom();
  const calls = [];
  let serverState = { active: false, corrupt: false, reason: null, scope: "global" };
  let failNextGet = false;

  const fetchFn = async (url, opts) => {
    calls.push([opts.method, url]);
    if (url === routes.getEstop) {
      if (failNextGet) {
        failNextGet = false;
        return jsonRes(503, { error: { code: "estop_store_error" } });
      }
      return jsonRes(200, serverState);
    }
    return jsonRes(404, { error: { code: "not_found" } });
  };

  const mounted = sandbox.fwEstopBanner.mount({
    document: dom.document,
    routes,
    fetch: fetchFn,
    confirm: () => true,
    autoRefresh: false,
  });

  // Connect real delegate_events SSE listener to Estop controller.
  let sseInstance = null;
  class FakeEventSource {
    constructor(url) {
      this.url = url;
      this.listeners = new Map();
      this.readyState = 1;
      sseInstance = this;
    }
    addEventListener(type, fn) {
      const list = this.listeners.get(type) || [];
      list.push(fn);
      this.listeners.set(type, list);
    }
    emit(type, data, lastEventId = "") {
      for (const fn of this.listeners.get(type) || []) {
        fn({ data: JSON.stringify(data), lastEventId });
      }
    }
    close() { this.readyState = 2; }
  }
  FakeEventSource.CLOSED = 2;

  const stream = sandbox.fwDelegateEvents.connect({
    url: routes.getEventsStream,
    EventSource: FakeEventSource,
    onChange() {},
    onLocalReading: (payload) => mounted.controller.handleSseEvent(payload),
    onHeartbeat: () => mounted.controller.handleHeartbeat(),
  });

  // Initial GET confirms inactive.
  await mounted.controller.refresh();
  assert.equal(mounted.controller.getState().active, false);
  assert.equal(mounted.banner.hidden, true);

  // 1. SSE estop_changed active=true immediately shows pause banner and confirms via GET /v1/estop.
  serverState = {
    active: true,
    corrupt: false,
    reason: "<script>alert(1)</script> maintenance",
    activated_at: "2026-12-22T05:00:00Z",
    activated_by: "local_api",
    scope: "global",
  };
  sseInstance.emit("local_reading_updated", {
    snapshot: { truncated: true, reason: "estop_changed", estop: { active: true } },
    updated_at: null,
  }, "ep1-1");
  assert.equal(mounted.banner.hidden, false, "banner must show immediately on engage marker");
  await flush();
  await flush();
  assert.equal(mounted.controller.getState().active, true);
  assert.equal(mounted.controller.getState().unconfirmed, false);
  assert.match(dom.byId.get("fwEstopBannerText").textContent, /<script>alert\(1\)<\/script> maintenance/);

  // 2. SSE estop_changed active=false when GET fails MUST keep banner visible fail-closed.
  serverState = { active: false, corrupt: false, reason: null, scope: "global" };
  failNextGet = true;
  sseInstance.emit("local_reading_updated", {
    snapshot: { truncated: true, reason: "estop_changed", estop: { active: false } },
    updated_at: null,
  }, "ep1-2");
  await flush();
  await flush();
  assert.equal(mounted.controller.getState().active, true, "failed GET must stay fail-closed");
  assert.equal(mounted.controller.getState().unconfirmed, true);
  assert.equal(mounted.banner.hidden, false);

  // 3. Subsequent heartbeat retries confirmation GET and releases banner once confirmed.
  sseInstance.emit("heartbeat", { timestamp: "2026-12-22T05:00:20Z" });
  await flush();
  await flush();
  assert.equal(mounted.controller.getState().active, false);
  assert.equal(mounted.controller.getState().unconfirmed, false);
  assert.equal(mounted.banner.hidden, true);
  assert.ok(calls.some(([m, u]) => m === "GET" && u === routes.getEstop));

  stream.close();
});

test("cookie-only browser falls back to GET /v1/status while keeping pause banner live", async () => {
  const routes = await loadRoutes();
  const sandbox = loadEstopRuntime();
  const dom = makeFakeDom();
  const seen = [];

  const fetchFn = async (url, opts) => {
    seen.push([opts.method, url, opts.headers.get("Authorization")]);
    if (sandbox.harnessBearer) return jsonRes(200, { active: true, reason: "private" });
    if (url === routes.getEstop) return jsonRes(401, { error: { code: "unauthorized" } });
    if (url === routes.getStatus) {
      return jsonRes(200, { schema_version: 1, status: {}, estop: { active: true } });
    }
    return jsonRes(404, { error: { code: "not_found" } });
  };

  installPrivateFetch(sandbox, fetchFn, "fixture");
  const mounted = sandbox.fwEstopBanner.mount({
    document: dom.document,
    routes,
    autoRefresh: false,
  });
  await mounted.controller.refresh();
  assert.equal(mounted.controller.getState().reason, "private");
  sandbox.harnessBearer = "";
  await mounted.controller.refresh();
  const st = mounted.controller.getState();
  assert.equal(st.reason, null);
  assert.equal(st.canControl, false);
  assert.equal(st.active, true);
  assert.equal(mounted.banner.hidden, false);
  assert.equal(dom.byId.get("fwEstopEngageBtn").disabled, true);
  assert.equal(dom.byId.get("fwEstopBannerResumeBtn").hidden, true);
  assert.deepEqual(seen, [
    ["GET", "/v1/estop", "Bearer fixture"],
    ["GET", "/v1/estop", null],
    ["GET", "/v1/status", null],
  ]);
});

test("operator Engage and Resume buttons call POST and DELETE on V1_ROUTES.postEstop / deleteEstop", async () => {
  const routes = await loadRoutes();
  const sandbox = loadEstopRuntime();
  const dom = makeFakeDom();
  const calls = [];

  const fetchFn = async (url, opts) => {
    calls.push([opts.method, url, opts.body || null]);
    assert.equal(opts.headers.get("Authorization"), "Bearer fixture");
    if (opts.method === "GET" && url === routes.getEstop) {
      return jsonRes(200, { active: false, corrupt: false, scope: "global" });
    }
    if (opts.method === "POST" && url === routes.postEstop) {
      const parsed = JSON.parse(opts.body);
      return jsonRes(200, {
        active: true,
        corrupt: false,
        reason: parsed.reason,
        activated_by: "local_api",
        activated_at: "2026-12-22T05:10:00Z",
        scope: "global",
      });
    }
    if (opts.method === "DELETE" && url.startsWith(routes.deleteEstop)) {
      return jsonRes(200, { active: false, corrupt: false, scope: "global" });
    }
    return jsonRes(404, { error: { code: "not_found" } });
  };

  installPrivateFetch(sandbox, fetchFn, "fixture");
  const mounted = sandbox.fwEstopBanner.mount({
    document: dom.document,
    routes,
    confirm: () => true,
    autoRefresh: false,
  });
  await mounted.controller.refresh();
  for (const path of ["/v1/estop/x", "/v1/status-extra", "/v1/unlisted", "https://other.test/v1/estop"]) {
    assert.throws(() => sandbox.fwPrivateFetch(path), /Unexpected private API route/);
  }
  dom.byId.get("fwEstopReasonInput").value = "planned deploy";
  dom.byId.get("fwEstopEngageBtn").click();
  await flush();
  await flush();
  assert.equal(mounted.controller.getState().active, true);
  assert.equal(mounted.controller.getState().reason, "planned deploy");
  assert.equal(mounted.banner.hidden, false);

  assert.equal(mounted.controller.handleSseEvent({ snapshot: { estop: { active: true } } }), false);
  assert.equal(mounted.controller.getState().unconfirmed, false);
  await flush();
  dom.byId.get("fwEstopResumeBtn").click();
  await flush();
  await flush();
  assert.equal(mounted.controller.getState().active, false);
  assert.equal(mounted.banner.hidden, true);
  assert.deepEqual(calls, [
    ["GET", routes.getEstop, null],
    ["POST", routes.postEstop, JSON.stringify({ reason: "planned deploy" })],
    ["DELETE", `${routes.deleteEstop}?activated_at=${encodeURIComponent("2026-12-22T05:10:00Z")}&activated_by=local_api`, null],
  ]);
});

const stopIdentity = { activated_at: "2026-12-22T05:10:00Z", activated_by: "local_api" };

for (const change of [{ activated_at: "later" }, { activated_by: "another" }]) {
  test("Resume rejects replacement during confirmation by " + Object.keys(change), async () => {
    const dom = makeFakeDom();
    let resolve, record = { active: true, ...stopIdentity };
    const methods = [];
    const { controller } = loadEstopRuntime().fwEstopBanner.mount({
      document: dom.document, routes: await loadRoutes(), autoRefresh: false,
      confirm: () => new Promise(done => { resolve = done; }),
      fetch: async (_, opts) => { methods.push(opts.method); return jsonRes(200, record); },
    });
    await controller.refresh();
    dom.byId.get("fwEstopBannerResumeBtn").click();
    record = { ...record, ...change };
    await controller.refresh();
    resolve(true);
    await flush();
    assert.deepEqual(methods, ["GET", "GET"]);
    assert.match(controller.getState().error, /Stop changed/);
    assert.equal(controller.getState().active, true);
  });
}

test("Resume reconciles a daemon conflict and never retries an unidentified stop", async () => {
  const dom = makeFakeDom();
  const seen = [];
  let record = { active: true, ...stopIdentity };
  const { controller } = loadEstopRuntime().fwEstopBanner.mount({
    document: dom.document, routes: await loadRoutes(), autoRefresh: false, confirm: () => true,
    fetch: async (url, opts) => {
      if (opts.method === "GET") return jsonRes(200, record);
      assert.equal(opts.body, undefined, "DELETE /v1/estop must send no body");
      const q = new URL(url, "https://example.invalid").searchParams;
      seen.push({ activated_at: q.get("activated_at"), activated_by: q.get("activated_by") });
      record = { ...record, activated_by: "replacement" };
      return jsonRes(409, { error: { code: "estop_changed" } });
    },
  });
  await controller.refresh();
  dom.byId.get("fwEstopResumeBtn").click();
  await flush(); await flush();
  assert.equal(controller.getState().activated_by, "replacement");
  assert.match(dom.byId.get("fwEstopDetail").textContent, /Stop changed/);
  record = { active: true };
  await controller.refresh();
  assert.equal(dom.byId.get("fwEstopResumeBtn").disabled, true);
  await controller.clear();
  assert.deepEqual(seen, [stopIdentity]);
});

test("ESTOP deadlines cover stalled fetch and body reads, then reconcile mutations only by GET", async t => {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"] });
  const routes = await loadRoutes();
  for (const method of ["GET", "POST", "DELETE"]) {
    for (const phase of ["fetch", "body"]) {
      const dom = makeFakeDom();
      const calls = [];
      const headers = Promise.withResolvers();
      const stalled = Promise.withResolvers();
      const recovery = Promise.withResolvers();
      const wasPaused = method === "DELETE";
      let signal;
      const mounted = loadEstopRuntime().fwEstopBanner.mount({
        document: dom.document, routes, autoRefresh: false,
        fetch: async (_, opts) => {
          calls.push(opts.method);
          if (calls.length === 1) return jsonRes(200, { active: wasPaused, ...stopIdentity });
          if (calls.length > 2) return recovery.promise;
          signal = opts.signal;
          return phase === "fetch" ? stalled.promise : headers.promise;
        },
      });
      const ctrl = mounted.controller;
      await ctrl.refresh();
      const pending = method === "GET" ? ctrl.refresh() : method === "POST" ? ctrl.engage() : ctrl.clear();
      await flush();
      assert.equal(dom.byId.get("fwEstopRefreshBtn").disabled, method !== "GET");
      // Receiving headers midway through the request must not restart the deadline.
      t.mock.timers.tick(6000);
      headers.resolve({ ok: true, status: 200, json: () => stalled.promise });
      await flush();
      t.mock.timers.tick(3999);
      assert.equal(signal.aborted, false);
      t.mock.timers.tick(1);
      await flush();
      assert.equal(signal.aborted, true, method + " " + phase);
      await pending;
      assert.equal(ctrl.getState().unconfirmed, true);
      assert.equal(ctrl.getState().busy, false);
      assert.equal(dom.byId.get("fwEstopRefreshBtn").disabled, false);
      assert.equal(dom.byId.get("fwEstopEngageBtn").disabled, false);
      assert.equal(mounted.banner.hidden, !wasPaused);
      if (wasPaused) assert.equal(dom.byId.get("fwEstopBannerResumeBtn").disabled, true);
      assert.match(ctrl.getState().error, /timed out/i);
      if (method === "GET") assert.equal(ctrl.handleHeartbeat(), true);
      assert.equal(ctrl.handleHeartbeat(), false);
      assert.deepEqual(calls, ["GET", method, "GET"]);
      recovery.resolve(jsonRes(200, { active: !wasPaused, ...stopIdentity }));
      await flush();
      assert.equal(ctrl.getState().unconfirmed, false);
      assert.equal(mounted.banner.hidden, wasPaused);
      if (method !== "GET") assert.match(ctrl.getState().error, /timed out/i);
      // A WebView that ignores abort can still deliver the stale result.
      const late = { active: wasPaused, ...stopIdentity };
      stalled.resolve(phase === "fetch" ? jsonRes(200, late) : late);
      await flush();
      assert.equal(ctrl.getState().active, !wasPaused);
      assert.equal(ctrl.handleHeartbeat(), false);
      assert.equal(calls.length, 3);
    }
  }
});

test("a failed stream resnapshot retries on heartbeats with capped backoff until the pause is visible", async t => {
  t.mock.timers.enable({ apis: ["Date"] });
  const api = loadEstopRuntime().fwEstopBanner;
  let calls = 0;
  let reply = jsonRes(200, { active: false });
  const mounted = api.mount({
    document: makeFakeDom().document, routes: await loadRoutes(), autoRefresh: false,
    fetch: async () => { calls++; return reply; },
  });
  api.activeController = mounted.controller;
  await api.refresh();
  reply = jsonRes(503, { error: "unavailable" });
  const stale = await api.refresh({ preserveError: true });
  assert.equal(stale.stale, true);
  assert.equal(stale.unconfirmed, false);
  assert.equal(mounted.banner.hidden, true);
  for (const delay of [0, 1000, 2000, 4000, 8000, 16000, 30000, 30000]) {
    const before = calls;
    if (delay) {
      t.mock.timers.tick(delay - 1);
      assert.equal(api.handleHeartbeat(), false);
      t.mock.timers.tick(1);
    }
    assert.equal(api.handleHeartbeat(), true);
    assert.equal(api.handleHeartbeat(), false);
    await flush();
    assert.equal(calls, before + 1);
  }
  reply = jsonRes(200, { active: true });
  t.mock.timers.tick(30000);
  assert.equal(api.handleHeartbeat(), true);
  await flush();
  assert.equal(mounted.banner.hidden, false);
  assert.equal(api.handleHeartbeat(), false);
  reply = jsonRes(503, {});
  await api.refresh({ preserveError: true });
  assert.equal(api.handleHeartbeat(), true, "confirmation reset the backoff");
  await flush();
});

test("ordinary inactive readings recover a failed resnapshot without an idle heartbeat", async () => {
  const replies = [jsonRes(200, { active: false }), jsonRes(503, {}), jsonRes(200, { active: true })];
  const { controller: ctrl, banner } = loadEstopRuntime().fwEstopBanner.mount({
    document: makeFakeDom().document, routes: await loadRoutes(), autoRefresh: false,
    fetch: async () => replies.shift(),
  });
  await ctrl.refresh();
  await ctrl.refresh({ preserveError: true });
  assert.equal(ctrl.getState().stale, true);
  assert.equal(banner.hidden, true);
  assert.equal(ctrl.handleSseEvent({ snapshot: { estop: { active: false } } }), true);
  await flush();
  assert.equal(ctrl.getState().stale, false);
  assert.equal(banner.hidden, false);
});

test("repeated ESTOP readings respect retry delays and leave pending confirmations intact", async t => {
  t.mock.timers.enable({ apis: ["Date"] });
  for (const active of [false, true]) {
    const pending = Promise.withResolvers();
    let calls = 0;
    const ctrl = loadEstopRuntime().fwEstopBanner.createController({
      routes: await loadRoutes(),
      fetch: async () => {
        calls++;
        if (calls === 1) return jsonRes(200, { active });
        if (calls <= 3) throw new Error("offline");
        return pending.promise;
      },
    });
    const reading = { snapshot: { estop: { active } } };
    await ctrl.refresh();
    await ctrl.refresh({ preserveError: true });
    assert.equal(ctrl.handleSseEvent(reading), true);
    await flush();
    t.mock.timers.tick(999);
    assert.equal(ctrl.handleSseEvent(reading), false);
    assert.equal(calls, 3);
    t.mock.timers.tick(1);
    assert.equal(ctrl.handleSseEvent(reading), true);
    for (let i = 0; i < 4; i++) assert.equal(ctrl.handleSseEvent(reading), false);
    pending.resolve(jsonRes(200, { active, reason: "confirmed" }));
    await flush();
    assert.equal(calls, 4);
    assert.equal(ctrl.getState().reason, "confirmed");
    assert.equal(ctrl.getState().unconfirmed, false);
    assert.equal(ctrl.getState().stale, false);
  }
});

test("ESTOP transitions and explicit markers bypass backoff while repeated clear readings wait", async () => {
  let calls = 0;
  const ctrl = loadEstopRuntime().fwEstopBanner.createController({
    routes: await loadRoutes(),
    fetch: async () => ++calls === 1 ? jsonRes(200, { active: false }) : jsonRes(503, {}),
  });
  const reading = (active, reason) => ctrl.handleSseEvent({ snapshot: { estop: { active }, reason } });
  await ctrl.refresh();
  await ctrl.refresh();
  await ctrl.refresh();
  assert.equal(reading(true), true);
  assert.equal(ctrl.getState().active, true);
  await flush();
  assert.equal(reading(false), true);
  await flush();
  assert.equal(ctrl.getState().active, true, "a reading cannot release the pause");
  assert.equal(reading(false), false);
  assert.equal(reading(false, "estop_changed"), true);
  await flush();
  assert.equal(calls, 6);
});

test("failed mutations reconcile from GET without SSE", async () => {
  const calls = [];
  let active = false;
  const dom = makeFakeDom();
  const { controller: ctrl } = loadEstopRuntime().fwEstopBanner.mount({
    document: dom.document,
    routes: await loadRoutes(),
    autoRefresh: false,
    fetch: async (_, { method }) => {
      calls.push(method);
      if (method === "GET") return jsonRes(200, { active, ...stopIdentity });
      active = method === "POST";
      return jsonRes(503, { error: { code: "estop_store_error" } });
    },
  });
  const assertErrorShown = () => {
    assert.equal(ctrl.getState().error, "estop_store_error");
    assert.match(dom.byId.get("fwEstopDetail").textContent, /estop_store_error/);
  };
  await ctrl.refresh();
  await ctrl.engage("maintenance");
  await flush();
  assert.equal(ctrl.getState().active, true);
  assertErrorShown();
  await ctrl.clear();
  await flush();
  assert.equal(ctrl.getState().active, false);
  assertErrorShown();
  assert.deepEqual(calls, ["GET", "POST", "GET", "DELETE", "GET"]);
  await ctrl.refresh();
  assert.equal(ctrl.getState().error, null);
});

function sourceBlock(startMarker, endMarker) {
  const start = INDEX_HTML.indexOf(startMarker);
  const end = INDEX_HTML.indexOf(endMarker, start);
  assert.ok(start >= 0 && end > start, startMarker);
  return INDEX_HTML.slice(start, end);
}

test("both bearer-connect paths refresh a read-only ESTOP banner into operator controls", async () => {
  const routes = await loadRoutes();
  const harnessConnect = () => {
    const elements = {};
    return {
      source: sourceBlock('$("harnessConnect").onclick', 'request("GET");') + "};",
      globals: {
        $: (id) => (elements[id] ||= { value: id === "harnessBearer" ? "fixture" : "" }),
        add: {}, form: {}, render() {}, mcpPanelController: null,
      },
      connect: 'globalThis.$("harnessConnect").onclick()',
    };
  };
  const mcpSetBearer = () => ({
    source: "globalThis.mcpOptions = {" + sourceBlock("setBearer: (token)", "setupAutomation();").replace(/\}\);\s*$/, "") + "};",
    globals: {},
    connect: 'mcpOptions.setBearer("fixture")',
  });
  for (const path of [harnessConnect(), mcpSetBearer()]) {
    const sandbox = loadEstopRuntime();
    const dom = makeFakeDom();
    installPrivateFetch(sandbox, async (url, opts) => {
      if (url !== routes.getEstop) return jsonRes(200, { estop: { active: false } });
      if (opts.headers.get("Authorization") !== "Bearer fixture") return jsonRes(401, {});
      return jsonRes(200, { active: false });
    }, "");
    const mounted = sandbox.fwEstopBanner.mount({ document: dom.document, routes, autoRefresh: false });
    sandbox.fwEstopBanner.activeController = mounted.controller;
    await mounted.controller.refresh();
    assert.equal(mounted.controller.getState().canControl, false);
    Object.assign(sandbox, path.globals);
    vm.runInNewContext(path.source, sandbox);
    vm.runInNewContext(path.connect, sandbox);
    await flush();
    await flush();
    assert.equal(mounted.controller.getState().canControl, true, path.connect);
    assert.equal(dom.byId.get("fwEstopEngageBtn").disabled, false);
  }
});

test("wrong bearer falls back to the session cookie for a read-only paused banner", async () => {
  const routes = await loadRoutes();
  const sandbox = loadEstopRuntime();
  const dom = makeFakeDom();
  // The daemon rejects any request carrying a bad bearer, even with a good cookie.
  installPrivateFetch(sandbox, async (url, opts) => {
    if (opts.headers.get("Authorization")) return jsonRes(401, { error: { code: "unauthorized" } });
    if (url === routes.getStatus) return jsonRes(200, { estop: { active: true } });
    return jsonRes(401, { error: { code: "unauthorized" } });
  }, "mistyped");
  const mounted = sandbox.fwEstopBanner.mount({ document: dom.document, routes, autoRefresh: false });
  await mounted.controller.refresh();
  const st = mounted.controller.getState();
  assert.deepEqual([st.active, st.stale, st.error, st.canControl], [true, false, null, false]);
  assert.equal(mounted.banner.hidden, false);
  assert.equal(dom.byId.get("fwEstopEngageBtn").disabled, true);
  assert.equal(dom.byId.get("fwEstopResumeBtn").disabled, true);
});

test("stale in-flight GET arriving after SSE estop_changed never hides active ESTOP banner", async () => {
  const routes = await loadRoutes();
  const sandbox = loadEstopRuntime();
  const dom = makeFakeDom();

  let resolveFirstGet = null;
  let getCount = 0;
  const fetchFn = async (url) => {
    if (url === routes.getEstop) {
      getCount += 1;
      if (getCount === 1) {
        return new Promise((resolve) => {
          resolveFirstGet = () => resolve(jsonRes(200, { active: false, corrupt: false, scope: "global" }));
        });
      }
      if (getCount === 2) {
        return jsonRes(503, { error: { code: "estop_store_error" } });
      }
      return jsonRes(200, {
        active: true,
        corrupt: false,
        reason: "confirmed after sse",
        activated_by: "local_api",
        scope: "global",
      });
    }
    return jsonRes(404, { error: { code: "not_found" } });
  };

  const mounted = sandbox.fwEstopBanner.mount({
    document: dom.document,
    routes,
    fetch: fetchFn,
    autoRefresh: false,
  });

  // Start initial GET (in-flight, will eventually return active=false).
  const firstRefresh = mounted.controller.refresh();
  await flush();
  assert.equal(getCount, 1);

  // Newer SSE engage marker arrives while GET #1 is still in flight.
  mounted.controller.handleSseEvent({
    snapshot: { truncated: true, reason: "estop_changed", estop: { active: true } },
    updated_at: null,
  });
  assert.equal(mounted.controller.getState().active, true);
  assert.equal(mounted.controller.getState().unconfirmed, true);
  assert.equal(mounted.banner.hidden, false);

  // Stale GET #1 resolves with active=false; queued GET #2 fails 503.
  // Banner MUST remain visible fail-closed throughout.
  resolveFirstGet();
  await firstRefresh;
  assert.equal(getCount, 2);
  assert.equal(mounted.controller.getState().active, true, "stale GET must not clear active ESTOP");
  assert.equal(mounted.controller.getState().unconfirmed, true);
  assert.equal(mounted.banner.hidden, false);

  // Heartbeat retries confirmation GET #3 and confirms active metadata.
  assert.equal(mounted.controller.handleHeartbeat(), true);
  await flush();
  await flush();
  assert.equal(getCount, 3);
  assert.equal(mounted.controller.getState().active, true);
  assert.equal(mounted.controller.getState().unconfirmed, false);
  assert.equal(mounted.controller.getState().reason, "confirmed after sse");
  assert.equal(mounted.banner.hidden, false);
});

test("transient 401 does not permanently latch canControl false and recovers on refresh", async () => {
  const routes = await loadRoutes();
  const sandbox = loadEstopRuntime();
  const dom = makeFakeDom();
  let authorized = false;

  const fetchFn = async (url, opts) => {
    if (opts.method === "GET" && url === routes.getEstop) {
      if (!authorized) return jsonRes(401, { error: { code: "unauthorized" } });
      return jsonRes(200, { active: false, corrupt: false, scope: "global" });
    }
    if (opts.method === "POST" && url === routes.postEstop) {
      if (!authorized) return jsonRes(401, { error: { code: "unauthorized" } });
      return jsonRes(200, { active: true, corrupt: false, reason: "recovered", scope: "global" });
    }
    if (opts.method === "GET" && url === routes.getStatus) {
      return jsonRes(200, { schema_version: 1, status: {}, estop: { active: false } });
    }
    return jsonRes(404, { error: { code: "not_found" } });
  };

  const mounted = sandbox.fwEstopBanner.mount({
    document: dom.document,
    routes,
    fetch: fetchFn,
    confirm: () => true,
    autoRefresh: false,
  });

  // 1. Initial GET gets 401 -> falls back to /v1/status and disables controls.
  await mounted.controller.refresh();
  assert.equal(mounted.controller.getState().canControl, false);
  assert.equal(dom.byId.get("fwEstopEngageBtn").disabled, true);
  assert.equal(dom.byId.get("fwEstopRefreshBtn").disabled, false);

  // 2. Bearer auth becomes available -> clicking Refresh re-probes GET /v1/estop and recovers controls.
  authorized = true;
  dom.byId.get("fwEstopRefreshBtn").click();
  await flush();
  await flush();
  assert.equal(mounted.controller.getState().canControl, true);
  assert.equal(dom.byId.get("fwEstopEngageBtn").disabled, false);

  // 3. Transient 401 on POST disables controls, then refresh recovers again.
  authorized = false;
  await mounted.controller.engage("transient");
  assert.equal(mounted.controller.getState().canControl, false);
  authorized = true;
  await mounted.controller.refresh();
  assert.equal(mounted.controller.getState().canControl, true);
  await mounted.controller.engage("recovered");
  assert.equal(mounted.controller.getState().active, true);
});

test("inactive GET started during POST cannot clear the committed pause", async () => {
  const routes = await loadRoutes();
  const dom = makeFakeDom();
  let resolvePost, resolveGet;
  const { controller, banner } = loadEstopRuntime().fwEstopBanner.mount({
    document: dom.document, routes, autoRefresh: false,
    fetch: (_, opts) => new Promise(resolve => {
      if (opts.method === "POST") resolvePost = resolve;
      else resolveGet = resolve;
    }),
  });
  const post = controller.engage("incident");
  const get = controller.refresh();
  resolvePost(jsonRes(200, { active: true, reason: "incident" }));
  await post;
  resolveGet(jsonRes(200, { active: false }));
  await get;
  assert.equal(controller.getState().active, true);
  assert.equal(banner.hidden, false);
});

test("passive SSE, heartbeat and resync refreshes keep a failed mutation error until an explicit refresh", async () => {
  const routes = await loadRoutes();
  const marker = { snapshot: { truncated: true, reason: "estop_changed", estop: { active: true } } };
  const failure = () => jsonRes(503, { error: { code: "estop_store_error" } });
  for (const mutation of [ctrl => ctrl.clear(), ctrl => ctrl.engage("incident")]) {
    const dom = makeFakeDom();
    const sandbox = loadEstopRuntime();
    let heldGet = null;
    let holdNextGet = false;
    let getFails = false;
    const mounted = sandbox.fwEstopBanner.mount({
      document: dom.document, routes, autoRefresh: false,
      fetch: async (_, opts) => {
        if (opts.method !== "GET") return failure();
        if (getFails) return failure();
        const res = jsonRes(200, { active: true, ...stopIdentity });
        if (!holdNextGet) return res;
        holdNextGet = false;
        return new Promise(resolve => { heldGet = () => resolve(res); });
      },
    });
    const ctrl = mounted.controller;
    sandbox.fwEstopBanner.activeController = ctrl;
    const assertErrorShown = label => {
      assert.equal(ctrl.getState().error, "estop_store_error", label);
      assert.match(dom.byId.get("fwEstopDetail").textContent, /estop_store_error/, label);
    };
    const settle = async () => { await flush(); await flush(); await flush(); };

    // Marker arrives while the reconciliation GET is still in flight.
    await ctrl.refresh();
    holdNextGet = true;
    await mutation(ctrl);
    assert.equal(ctrl.handleSseEvent(marker), true);
    heldGet();
    await settle();
    assertErrorShown("marker during reconciliation");

    // Marker arrives after reconciliation has resolved.
    assert.equal(ctrl.handleSseEvent(marker), true);
    await settle();
    assertErrorShown("marker after reconciliation");
    assert.equal(ctrl.handleSseEvent({ snapshot: { reason: "estop_changed" } }), true);
    await settle();
    assertErrorShown("marker without a flag");

    // Heartbeat retry after a failed confirmation GET.
    getFails = true;
    ctrl.handleSseEvent(marker);
    await settle();
    getFails = false;
    assert.equal(ctrl.handleHeartbeat(), true);
    await settle();
    assert.equal(ctrl.getState().unconfirmed, false);
    assertErrorShown("heartbeat retry");

    // Stream resync goes through the global entry point.
    await sandbox.fwEstopBanner.refresh({ preserveError: true });
    assertErrorShown("stream resync");

    await ctrl.refresh();
    assert.equal(ctrl.getState().error, null);
  }
  assert.match(INDEX_HTML, /fwEstopBanner\?\.refresh\?\.\(\{ preserveError: true \}\)\.catch/);
});

test("a GET issued before a mutation failed is discarded and its errors never replace the mutation error", async () => {
  const routes = await loadRoutes();
  const unavailable = () => jsonRes(503, { error: { code: "estop_store_error" } });
  for (const [name, wasActive] of [["engage", false], ["clear", true]]) {
    for (const status of [401, 503]) {
      const label = `${name} ${status}`;
      const code = status === 401 ? "unauthorized" : "estop_store_error";
      let settleMutation = null;
      let settleGet = null;
      let holdNextGet = false;
      let reconciliationGets = null;
      const { controller: ctrl } = loadEstopRuntime().fwEstopBanner.mount({
        document: makeFakeDom().document, routes, autoRefresh: false,
        fetch: (url, opts) => {
          if (opts.method !== "GET") return new Promise(resolve => { settleMutation = resolve; });
          if (reconciliationGets) {
            reconciliationGets.push(url);
            return Promise.resolve(unavailable());
          }
          if (holdNextGet) return new Promise(resolve => { settleGet = resolve; });
          return Promise.resolve(jsonRes(200, { active: wasActive, ...stopIdentity }));
        },
      });
      await ctrl.refresh();
      const mutation = ctrl[name]();
      holdNextGet = true;
      const concurrent = ctrl.refresh();
      settleMutation(jsonRes(status, { error: { code } }));
      await mutation;
      reconciliationGets = [];
      settleGet(jsonRes(200, { active: !wasActive }));
      await concurrent;
      const st = ctrl.getState();
      assert.deepEqual(reconciliationGets, [routes.getEstop], label);
      assert.equal(st.active, wasActive, label);
      assert.equal(st.canControl, status !== 401, label);
      assert.equal(st.stale, true, label);
      assert.equal(st.error, code, label);
    }
  }
});

test("failed /v1/status fallback and missing routes keep the mutation error during passive refreshes", async () => {
  const routes = await loadRoutes();
  for (const overrides of [{}, { getStatus: undefined }]) {
    const { controller: ctrl } = loadEstopRuntime().fwEstopBanner.mount({
      document: makeFakeDom().document, routes: { ...routes, ...overrides }, autoRefresh: false,
      fetch: async (url, opts) => {
        if (opts.method !== "GET") return jsonRes(503, { error: { code: "estop_store_error" } });
        if (url === routes.getEstop) return jsonRes(401, { error: { code: "unauthorized" } });
        return jsonRes(502, { error: { code: "status_unavailable" } });
      },
    });
    await ctrl.engage("incident");
    await ctrl.refresh({ preserveError: true });
    assert.equal(ctrl.getState().stale, true);
    assert.equal(ctrl.getState().error, "estop_store_error");
    await ctrl.refresh();
    assert.equal(ctrl.getState().error, overrides.hasOwnProperty("getStatus") ? "routes_unavailable" : "status_unavailable");
  }
});

test("409 estop_changed, 5xx, and invalid 2xx mutations lock Resume until reconciliation GET confirms", async () => {
  const routes = await loadRoutes();
  const cases = [
    ["409 estop_changed", () => jsonRes(409, { error: { code: "estop_changed" } })],
    ["502 bad gateway", () => jsonRes(502, { error: "bad_gateway" })],
    ["200 truncated JSON", () => ({ ok: true, status: 200, json: async () => { throw new SyntaxError("Unexpected end of JSON input"); } })],
    ["200 missing active flag", () => jsonRes(200, { ok: true })],
  ];
  for (const [label, reply] of cases) {
    const dom = makeFakeDom();
    const deleteCalls = [];
    let getCount = 0;
    const reconciliation = Promise.withResolvers();
    const { controller: ctrl } = loadEstopRuntime().fwEstopBanner.mount({
      document: dom.document, routes, autoRefresh: false, confirm: () => true,
      fetch: async (url, opts) => {
        if (opts.method === "GET") {
          return (++getCount === 1) ? jsonRes(200, { active: true, ...stopIdentity }) : reconciliation.promise;
        }
        if (opts.method === "DELETE") deleteCalls.push(url);
        return reply();
      },
    });
    await ctrl.refresh();
    assert.equal(dom.byId.get("fwEstopResumeBtn").disabled, false, label);
    assert.equal(dom.byId.get("fwEstopBannerResumeBtn").disabled, false, label);

    await ctrl.clear();
    assert.equal(ctrl.getState().unconfirmed, true, label + " locks state.unconfirmed");
    assert.equal(ctrl.getState().busy, false, label);
    assert.equal(dom.byId.get("fwEstopResumeBtn").disabled, true, label + " disables panel Resume");
    assert.equal(dom.byId.get("fwEstopBannerResumeBtn").disabled, true, label + " disables banner Resume");

    // Retrying Resume while reconciliation GET is still pending must not send a second DELETE.
    dom.byId.get("fwEstopResumeBtn").click();
    await ctrl.clear();
    await flush();
    assert.equal(deleteCalls.length, 1, label + " must not issue a second DELETE");

    reconciliation.resolve(jsonRes(200, { active: true, activated_at: "2026-12-22T05:20:00Z", activated_by: "replacement" }));
    await flush(); await flush();
    assert.equal(ctrl.getState().unconfirmed, false, label + " clears unconfirmed after GET");
    assert.equal(ctrl.getState().activated_by, "replacement", label);
    assert.equal(dom.byId.get("fwEstopResumeBtn").disabled, false, label + " re-enables Resume after GET");
    assert.equal(dom.byId.get("fwEstopBannerResumeBtn").disabled, false, label);
    assert.equal(deleteCalls.length, 1, label);
  }
});

test("ESTOP banner shows host-specific copy and sticky responsive styling", async () => {
  const routes = await loadRoutes(), dom = makeFakeDom();
  const mounted = loadEstopRuntime().fwEstopBanner.mount({
    document: dom.document, routes, hostLabel: "workstation-1:39180", autoRefresh: false,
    fetch: async () => jsonRes(200, { active: true, reason: "maintenance", ...stopIdentity }),
  });
  await mounted.controller.refresh();
  assert.equal(mounted.banner.hidden, false);
  assert.match(mounted.banner.style.cssText, /position:sticky[\s\S]*flex-wrap:wrap/);
  const text = dom.byId.get("fwEstopBannerText").textContent;
  assert.match(text, /ESTOP active on workstation-1:39180.*Other computers are unaffected\..*Reason: maintenance/);
});
