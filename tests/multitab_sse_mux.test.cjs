const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

const url = "/v1/events/stream";
const settle = () => new Promise(resolve => setImmediate(resolve));
const scripts = ["event_stream_cursor", "multitab_sse_mux", "delegate_events"].map(name =>
  new vm.Script(fs.readFileSync(path.join(__dirname, "../web/assets", name + ".js"), "utf8")));

function browser(initialLock = Promise.resolve()) {
  const sources = [], channels = new Set(), queues = new Map();
  class EventSource {
    static CLOSED = 2;
    constructor(url) {
      this.url = url;
      this.handlers = {};
      this.readyState = 0;
      sources.push(this);
    }
    addEventListener(type, fn) { this.handlers[type] = fn; }
    send(type, payload, lastEventId = "") {
      this.handlers[type]({ data: JSON.stringify(payload), lastEventId });
    }
    close() { this.readyState = 2; }
  }
  class BroadcastChannel {
    constructor(name) { this.name = name; channels.add(this); }
    postMessage(data) {
      for (const peer of channels) {
        if (peer === this || peer.name !== this.name) continue;
        queueMicrotask(() => { if (channels.has(peer)) peer.onmessage({ data: structuredClone(data) }); });
      }
    }
    close() { channels.delete(this); }
  }
  const locks = {
    request(name, { signal }, callback) {
      const previous = queues.get(name) ?? initialLock;
      const held = previous.then(() => {
        signal.throwIfAborted();
        return callback();
      });
      queues.set(name, held.catch(() => {}));
      return held;
    },
  };
  function tab() {
    const page = new EventTarget();
    const ctx = vm.createContext({ EventSource, BroadcastChannel, navigator: { locks }, AbortController,
      addEventListener: page.addEventListener.bind(page), removeEventListener: page.removeEventListener.bind(page) });
    for (const script of scripts) script.runInContext(ctx);
    const timers = new Set(), changes = [], readings = [], snapshots = [];
    const storage = { getItem() { return this.cursor; }, setItem(_, id) { this.cursor = id; } };
    const stream = ctx.fwDelegateEvents.connect({
      url, storage, onChange: batch => changes.push(...batch.map(item => item.task_id)),
      onLocalReading: payload => readings.push(payload.snapshot.reason),
      onOpenRequests: payload => snapshots.push(payload.approvals.items.length),
      setTimeout(fn) { timers.add(fn); return fn; }, clearTimeout(fn) { timers.delete(fn); },
    });
    function flush() { for (const fn of [...timers]) { timers.delete(fn); fn(); } }
    return { page, changes, readings, snapshots, storage, flush, close: stream.close };
  }
  const ctx = vm.createContext({ EventSource, BroadcastChannel, navigator: { locks }, AbortController });
  scripts[1].runInContext(ctx);
  const connect = opts => ctx.FW_MULTITAB_SSE_MUX.connect({ url, ...opts });
  return { sources, channels, tab, connect, EventSource };
}

test("three tabs share delegate, estop and cursor events and promote one follower", async () => {
  const { sources, channels, tab } = browser();
  const tabs = [tab(), tab(), tab()];
  await settle();
  assert.equal(sources.length, 1);
  sources[0].send("delegate_state_changed", { task_id: "a" }, "e-1");
  sources[0].send("estop_changed", { snapshot: { reason: "estop_changed" } }, "e-2");
  await settle();
  for (const t of tabs) {
    t.flush();
    assert.deepEqual(t.changes, ["a"]);
    assert.deepEqual(t.readings, ["estop_changed"]);
    assert.equal(t.storage.cursor, "e-2");
  }
  tabs[0].close();
  assert.equal(sources[0].readyState, 2);
  await settle();
  assert.equal(sources.length, 2);
  assert.equal(sources[1].url, url + "?since=e-2");
  sources[1].send("local_reading_updated", { snapshot: { reason: "estop_changed" } }, "e-3");
  sources[1].send("delegate_state_changed", { task_id: "b" }, "e-4");
  sources[1].send("model_catalog_drift", {}, "e-5");
  await settle();
  for (const t of tabs.slice(1)) {
    t.flush();
    assert.deepEqual(t.changes, ["a", "b"]);
    assert.equal(t.readings.length, 2);
    assert.equal(t.storage.cursor, "e-5");
    t.close();
  }
  await settle();
  assert.equal(channels.size, 0);
  assert.equal(sources.length, 2);
});

test("closing a queued follower leaves the leader connected and skips it on handoff", async () => {
  const { sources, tab } = browser();
  const first = tab(), second = tab(), third = tab();
  await settle();
  second.close();
  assert.equal(sources[0].readyState, 0);
  first.page.dispatchEvent(new Event("pagehide"));
  await settle();
  assert.equal(sources[0].readyState, 2);
  assert.equal(sources.length, 2);
  first.page.dispatchEvent(new Event("pageshow"));
  await settle();
  assert.equal(sources.length, 2);
  sources[1].send("delegate_state_changed", { task_id: "restored" }, "e-1");
  await settle();
  first.flush();
  assert.deepEqual(first.changes, ["restored"]);
  first.close();
  third.close();
});

test("late joiners receive the initial open requests without another socket", async () => {
  const { sources, tab } = browser();
  const first = tab();
  await settle();
  sources[0].onopen();
  sources[0].send("open_requests", { approvals: { items: [{}] }, secrets: { items: [] } });
  const second = tab();
  await settle();
  assert.deepEqual(first.snapshots, [1]);
  assert.deepEqual(second.snapshots, [1]);
  assert.equal(sources.length, 1);
  second.close();
  first.close();
});

test("open and transient errors propagate only within the same route", async () => {
  const { sources, connect } = browser();
  const streams = [connect(), connect(), connect({ url: "/other" })];
  const events = streams.map(stream => {
    const seen = [];
    stream.onopen = () => seen.push(stream.readyState);
    stream.onerror = () => seen.push(stream.readyState);
    return seen;
  });
  await settle();
  assert.equal(sources.length, 2);
  sources[0].onopen();
  sources[0].onerror();
  await settle();
  assert.deepEqual(events, [[1, 0], [1, 0], []]);
  streams.forEach(stream => stream.close());
});

test("missing, disabled or denied APIs fall back to direct connections", async () => {
  const { sources, channels, connect, EventSource } = browser();
  for (const opts of [{ locks: null }, { BroadcastChannel: null }, { enabled: false },
    { BroadcastChannel: class { constructor() { throw Error("denied"); } } }]) {
    const stream = connect(opts);
    assert.ok(stream instanceof EventSource);
    stream.close();
  }
  const stream = connect({ locks: { async request() { throw Error("denied"); } } });
  let cursor;
  stream.addEventListener("change", event => { cursor = event.lastEventId; });
  await settle();
  assert.equal(sources.length, 5);
  sources[4].send("change", {}, "e-9");
  assert.equal(cursor, "e-9");
  stream.close();
  assert.equal(channels.size, 0);
});

test("a failed goodbye still releases the lock to the next tab", async () => {
  const { sources, channels, connect } = browser();
  const leader = connect(), follower = connect();
  await settle();
  const [channel] = channels;
  channel.postMessage = () => { throw Error("channel closed"); };
  leader.close();
  await settle();
  assert.equal(sources[0].readyState, 2);
  assert.equal(sources.length, 2);
  assert.equal(channels.size, 1);
  follower.close();
});

test("followers resync once on first open even if hello preceded lock acquisition", async () => {
  let unlock;
  const { sources, connect } = browser(new Promise(resolve => { unlock = resolve; }));
  let joins = 0;
  const first = connect();
  const early = connect({ onJoin: () => joins++ });
  await settle();
  assert.equal(sources.length, 0);
  unlock();
  await settle();
  assert.equal(sources[0].readyState, 0);
  const late = connect({ onJoin: () => joins++ });
  await settle();
  assert.equal(joins, 0);
  sources[0].onopen();
  await settle();
  assert.equal(joins, 2);
  sources[0].onerror();
  sources[0].onopen();
  await settle();
  assert.equal(joins, 2);
  [early, late, first].forEach(stream => stream.close());
});

test("permanent source failure reaches the leader and every follower as CLOSED", async () => {
  const { sources, connect, EventSource } = browser();
  const streams = [connect(), connect(), connect()];
  const errors = streams.map(stream => {
    const seen = [];
    stream.onerror = () => seen.push(stream.readyState);
    return seen;
  });
  await settle();
  sources[0].onopen();
  sources[0].readyState = EventSource.CLOSED;
  sources[0].onerror();
  await settle();
  assert.deepEqual(errors, streams.map(() => [EventSource.CLOSED]));
  streams.forEach(stream => stream.close());
});
