"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const ROOT = path.join(__dirname, "..");
const html = require("./support/web_page.cjs").dashboardPage();
const eventsJs = fs.readFileSync(path.join(ROOT, "web", "assets", "delegate_events.js"), "utf8");

function section(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return html.slice(i, j);
}

const PHOTO_BYTES = 1200 * 1000;
const tick = () => new Promise(resolve => setImmediate(resolve));

// Runs the real attachment intake against a stub upload route.
async function attach(file, upload, dataUrl = "data:image/jpeg;base64," + "A".repeat(200)) {
  const { V1_ROUTES } = await import("../web/assets/generated/v1-routes.js");
  const toasts = [], bodies = [], released = [];
  const ctx = vm.createContext({
    window: { __fwSyncComposerButtons() {}, V1_ROUTES },
    state: { attachments: [], attachmentUploads: 0 },
    isTextLikeFile: () => false,
    renderAttachments() {},
    showToast: message => toasts.push(message),
    URL: { createObjectURL: f => "blob:" + f.name, revokeObjectURL: url => released.push(url) },
    FileReader: class { readAsDataURL() { this.result = dataUrl; this.onload(); } },
    Image: class {
      set src(_) { this.naturalWidth = 4032; this.naturalHeight = 3024; setImmediate(() => this.onload()); }
    },
    document: { createElement: () => ({ getContext: () => ({ drawImage() {} }),
      toDataURL() { return "data:image/jpeg;base64,SCALED-" + this.width + "x" + this.height; } }) },
    fetch: async (url, init) => { bodies.push({ url, body: JSON.parse(init.body) }); return upload(); },
  });
  vm.runInContext(section("    async function ingestAttachedFiles(", "    // Composer Ask Clarifying Questions"), ctx);
  const added = await ctx.window.fwAttachFiles([file]);
  return { added, toasts, bodies, released, attachments: ctx.state.attachments };
}

test("a 1.2 MB photo is resized before upload and a smaller one is sent as picked", async () => {
  const stored = () => ({ ok: true, status: 200, json: async () => ({ upload_id: "up-1" }) });
  const photo = await attach({ name: "photo.jpg", size: PHOTO_BYTES, type: "image/jpeg" }, stored);
  assert.equal(photo.added, 1);
  assert.equal(photo.bodies[0].url, "/v1/attachments");
  assert.equal(photo.bodies[0].body.data_url, "data:image/jpeg;base64,SCALED-2048x1536");
  assert.equal(photo.attachments[0].upload_id, "up-1");
  const small = await attach({ name: "small.jpg", size: 700 * 1024, type: "image/jpeg" }, stored);
  assert.doesNotMatch(small.bodies[0].body.data_url, /SCALED/);
});

test("a daemon without an uploads folder is named instead of failing later as too large", async () => {
  const off = () => ({ ok: false, status: 503, json: async () => ({ error: "uploads_unavailable" }) });
  const big = "data:image/jpeg;base64," + "A".repeat(64 * 1024);
  const photo = await attach({ name: "photo.jpg", size: 500 * 1024, type: "image/jpeg" }, off, big);
  assert.equal(photo.added, 0);
  assert.deepEqual(photo.released, ["blob:photo.jpg"]);
  assert.equal(photo.attachments.length, 0);
  assert.match(photo.toasts.at(-1), /Photo uploads are not set up on this daemon/);
  assert.match(photo.toasts.at(-1), /photo\.jpg/);
  // A tiny image still fits the text prompt body and stays attached inline.
  const icon = await attach({ name: "icon.png", size: 900, type: "image/png" }, off);
  assert.equal(icon.added, 1);
  assert.equal(icon.attachments[0].upload_id, "");
  assert.match(icon.attachments[0].data_url, /^data:image\/jpeg/);
});

function eventClient() {
  const timers = [], sources = [];
  class FakeSource {
    static CLOSED = 2;
    constructor(url) { this.url = url; this.readyState = 1; this.listeners = {}; sources.push(this); }
    addEventListener(name, fn) { this.listeners[name] = fn; }
    close() { this.readyState = FakeSource.CLOSED; this.closed = true; }
    send(data) { this.listeners.delegate_state_changed({ data: JSON.stringify(data) }); }
  }
  const ctx = vm.createContext({});
  vm.runInContext(eventsJs, ctx);
  const api = ctx.fwDelegateEvents;
  const batches = [];
  const client = api.connect({ url: "/v1/events/stream", EventSource: FakeSource, onChange: changes => batches.push(changes),
    random: () => 1, setTimeout: (fn, ms) => timers.push({ fn, ms }) - 1, clearTimeout: id => { timers[id] = null; } });
  const run = () => { const due = timers.splice(0); for (const t of due) t?.fn(); };
  return { api, client, sources, timers, batches, run };
}

test("delegate events coalesce a burst into one refresh with the newest state per run", () => {
  const { api, sources, timers, batches, run } = eventClient();
  assert.equal(sources[0].url, "/v1/events/stream");
  sources[0].send({ type: "delegate_state_changed", task_id: "run-1", state: "starting", transport: "sse" });
  sources[0].send({ type: "delegate_state_changed", task_id: "run-2", state: "starting" });
  sources[0].send({ type: "delegate_state_changed", task_id: "run-1", state: "completed" });
  sources[0].listeners.delegate_state_changed({ data: "not json" });
  sources[0].send({ type: "delegate_state_changed", task_id: 7 });
  assert.equal(batches.length, 0);
  assert.deepEqual(timers.map(t => t.ms), [api.COALESCE_MS]);
  run();
  assert.deepEqual(JSON.parse(JSON.stringify(batches)), [[
    { task_id: "run-1", state: "completed" }, { task_id: "run-2", state: "starting" }]]);
  assert.equal(JSON.stringify(api.parse('{"task_id":"x"}')), '{"task_id":"x","state":"unknown"}');
});

test("a closed event stream reconnects with backoff and close stops everything", () => {
  const { api, client, sources, timers, run } = eventClient();
  sources[0].onerror();
  assert.equal(timers.length, 0, "the browser retries a transient drop itself");
  sources[0].readyState = 2;
  sources[0].onerror();
  assert.deepEqual(timers.map(t => t.ms), [api.RETRY_MIN_MS]);
  run();
  assert.equal(sources.length, 2);
  sources[1].readyState = 2;
  sources[1].onerror();
  assert.deepEqual(timers.map(t => t.ms), [api.RETRY_MIN_MS * 2]);
  client.close();
  run();
  assert.equal(sources.length, 2);
  assert.equal(api.connect({ url: "/v1/events/stream", EventSource: undefined, onChange() {} }), null);
  assert.equal(api.connect({ EventSource: sources[0].constructor, onChange() {} }), null, "no route, no stream");
  assert.equal(sources.length, 2);
});

test("the page loads the event client and wires it to the strip, the open chat and the card clock", () => {
  assert.ok(html.includes('<script defer src="/assets/delegate_events.js"></script>'));
  const wiring = section("function onDelegateEvents(", "window.__fwCurrentT3 = currentT3;");
  assert.match(wiring, /window\.__fwRefreshOrchSubagentStrip\?\.\(\)/);
  assert.match(wiring, /refreshNativeT3\(chat\)/);
  assert.match(wiring, /refreshNativeDelegateCard\(change\.task_id\)/);
  assert.match(wiring, /!window\.FW_DEMO && window\.fwDelegateEvents/);
  assert.match(wiring, /connect\(\{\s+url: V1_ROUTES\.getEventsStream,\s+onChange: onDelegateEvents,/);
  assert.match(wiring, /onResync: \(\) => onStreamResync\(V1_ROUTES\.getDelegates\),\s+onOpenRequests,/);
  const scripts = [...html.matchAll(/<script defer src="\/assets\/(event_stream_cursor|delegate_events)\.js"><\/script>/g)];
  assert.deepEqual(scripts.map(m => m[1]), ["event_stream_cursor", "delegate_events"]);
  assert.match(html, /fetch\(V1_ROUTES\.getDelegatesId\.replace\("\{id\}", encodeURIComponent\(taskId\)\)/);
  const routes = fs.readFileSync(path.join(ROOT, "web/assets/generated/v1-routes.js"), "utf8");
  assert.match(routes, /getEventsStream: "\/v1\/events\/stream"/);
  assert.match(routes, /getDelegatesId: "\/v1\/delegates\/\{id\}"/);
  assert.match(wiring, /tickElapsed\(activeChatStream\(\)\), SUBAGENT_CLOCK_TICK_MS/);
  assert.ok(html.includes("window.__fwRefreshOrchSubagentStrip = refreshOrchSubagentStrip;"));
  const assets = fs.readFileSync(path.join(ROOT,
    "rust/crates/fw-daemon/src/web_host_routes/web_ui/embedded_assets.rs"), "utf8");
  assert.ok(assets.includes('"delegate_events.js"'));
  assert.ok(assets.includes('"event_stream_cursor.js"'));
});

test("W15 a stream resync re-reads the delegate list and rejects when it cannot", async () => {
  const setup = (read, chat = null) => {
    const calls = [];
    const ctx = vm.createContext({
      window: { __fwRefreshOrchSubagentStrip: () => calls.push("strip") },
      nativeDelegateView: 0, delegatesLoadedOnce: false, DELEGATE_LIST_LIMIT: 100,
      document: { getElementById: () => ({}) }, listEl: { hidden: true }, activeFilter: "all",
      allDelegates: ["old"], activeThreadId: "thr-1", currentT3: () => chat,
      fwPanelReadsInvalidate: url => calls.push("drop " + url),
      fwPanelRead: async url => { calls.push("read " + url); return { data: await read() }; },
      refreshNativeT3: (c, force) => calls.push("chat " + c.id + " " + force),
      refreshNativeDelegateCard: async id => calls.push("card " + id),
      isInlineSubagent: d => d.state === "running",
      activeChatStream: () => ({ querySelectorAll: () => [{ dataset: { subagentId: "shown" } }] }),
    });
    vm.runInContext(section("  const threadPolls = new Map();", "  function pollDelegateList(") +
      section("  async function onStreamResync(", "  if (!window.FW_DEMO && window.fwDelegateEvents)"), ctx);
    return { ctx, calls };
  };
  const url = "/v1/delegates?limit=100";
  const delegates = [
    { id: "live", parent_thread_id: "thr-1", state: "running" },
    { id: "shown", parent_thread_id: "thr-1", state: "completed" },
    { id: "done", parent_thread_id: "thr-1", state: "completed" },
    { id: "elsewhere", parent_thread_id: "thr-2", state: "running" },
  ];
  const own = setup(() => ({ delegates }));
  await own.ctx.onStreamResync("/v1/delegates");
  assert.deepEqual(own.calls, ["drop " + url, "read " + url, "strip", "card live", "card shown"]);
  assert.equal(own.ctx.window.__fwAllDelegates, delegates);
  const t3 = setup(() => ({ delegates }), { id: "chat" });
  await t3.ctx.onStreamResync("/v1/delegates");
  assert.deepEqual(t3.calls.slice(2), ["strip", "chat chat true"]);
  for (const read of [() => { throw new Error("HTTP 503"); }, () => ({}), () => ({ delegates: [null] })]) {
    const failed = setup(read);
    await assert.rejects(failed.ctx.onStreamResync("/v1/delegates"));
    assert.deepEqual(failed.ctx.allDelegates, ["old"]);
    assert.equal(failed.calls.length, 2);
  }
  // A payload that arrives before runtime_approvals.js waits for it.
  const { ctx } = setup(() => ({}));
  ctx.onOpenRequests("first");
  assert.equal(ctx.window.__fwOpenRequestsPayload, "first");
  const applied = [];
  ctx.window.fwOpenRequests = { apply: payload => applied.push(payload) };
  ctx.onOpenRequests("second");
  assert.deepEqual(applied, ["second"]);
});

test("delegate bursts refresh T3 only for matching or unknown threads", () => {
  const { api } = eventClient();
  let refreshes = 0;
  const ctx = vm.createContext({ window: {}, currentT3: () => ({ id: "a", tid: "t3:a" }),
    allDelegates: [{ id: "other", parent_thread_id: "b" }],
    refreshNativeT3() { refreshes++; } });
  vm.runInContext(section("  function onDelegateEvents(", "  window.__fwOnDelegateEvents"), ctx);
  const change = fields => api.parse(JSON.stringify({ task_id: "new", ...fields }));
  ctx.onDelegateEvents([change({ parent_thread_id: "b" }), change({ thread_id: "b" }), change({ task_id: "other" })]);
  assert.equal(refreshes, 0);
  ctx.onDelegateEvents([change({ thread_id: "b" }), change({ parent_thread_id: "t3:a" })]);
  ctx.onDelegateEvents([change({ thread_id: "a" })]);
  ctx.onDelegateEvents([change({})]);
  assert.equal(refreshes, 3);
});
