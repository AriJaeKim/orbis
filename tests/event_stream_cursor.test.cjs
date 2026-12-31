const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

const read = name => fs.readFileSync(path.join(__dirname, "..", "web", "assets", name), "utf8");
const KEY = "orbis.events.cursor.v1";
const plain = value => JSON.parse(JSON.stringify(value));
const settle = () => new Promise(resolve => setImmediate(resolve));

function tab(entries = {}) {
  const map = new Map(Object.entries(entries));
  return { map, getItem: k => map.get(k) ?? null, setItem: (k, v) => map.set(k, v), removeItem: k => map.delete(k) };
}

function load(globals = {}, files = ["event_stream_cursor.js", "delegate_events.js"]) {
  const ctx = vm.createContext({ ...globals });
  for (const file of files) vm.runInContext(read(file), ctx);
  return ctx;
}

// A stream client with a hand-driven clock. `run` fires the timers that are due now.
function client(options = {}, ctx = load()) {
  const sources = [], timers = [], batches = [], opened = [];
  class FakeSource {
    static CLOSED = 2;
    constructor(url) { this.url = url; this.readyState = 1; this.on = {}; sources.push(this); }
    addEventListener(name, fn) { this.on[name] = fn; }
    close() { this.readyState = 2; }
    send(name, data, lastEventId = "") {
      assert.ok(this.on[name], "no listener for " + name);
      this.on[name]({ data: typeof data === "string" ? data : JSON.stringify(data), lastEventId });
    }
  }
  const storage = options.storage ?? tab();
  const stream = ctx.fwDelegateEvents.connect({
    url: "/v1/events/stream", EventSource: FakeSource, storage,
    onChange: changes => batches.push(plain(changes)), onOpenRequests: p => opened.push(plain(p)),
    random: () => 1,
    setTimeout: (fn, ms) => { const timer = { fn, ms }; timers.push(timer); return timer; },
    clearTimeout: timer => { const i = timers.indexOf(timer); if (i >= 0) timers.splice(i, 1); },
    ...options,
  });
  const run = async () => { for (const timer of timers.splice(0)) timer.fn(); await settle(); };
  const change = (id, seq) => sources.at(-1).send("delegate_state_changed", { task_id: id, state: "running" }, seq);
  return { stream, sources, timers, batches, opened, storage, run, change };
}

const reset = (source, current, reason = "replay_evicted") => {
  source.send("stream_reset", { reason });
  source.send("resnapshot_required", { reason, oldest_available_cursor: null, current_cursor: current, replay_truncated: true });
};

test("W1 a committed cursor resumes the stream from sessionStorage", () => {
  const { fwEventCursor } = load();
  const storage = tab();
  const cursor = fwEventCursor.create({ url: "/s", storage });
  assert.equal(cursor.urlFor(), "/s");
  assert.equal(cursor.accept("ab12-7"), true);
  assert.equal(cursor.urlFor(), "/s", "an event that is not handled yet is asked for again");
  cursor.commit();
  assert.equal(cursor.urlFor(), "/s?since=ab12-7");
  assert.equal(storage.map.get(KEY), "ab12-7");
  assert.equal(fwEventCursor.create({ url: "/s?x=1", storage }).urlFor(), "/s?x=1&since=ab12-7");
});

test("W2 repeats are refused, a new epoch and an event without an ID are not", () => {
  const cursor = load().fwEventCursor.create({ url: "/s", storage: tab() });
  assert.deepEqual(["a-2", "a-2", "a-1", "a-3", "b-1", "", undefined, "garbage"].map(id => cursor.accept(id)),
    [true, false, false, true, true, true, true, true]);
  cursor.commit();
  assert.equal(cursor.urlFor(), "/s?since=b-1");
});

test("W3 sequence numbers beyond 2^53 stay exact", () => {
  const cursor = load().fwEventCursor.create({ url: "/s", storage: tab() });
  assert.equal(cursor.accept("a-9007199254740993"), true);
  assert.equal(cursor.accept("a-9007199254740992"), false);
  assert.equal(cursor.accept("a-9007199254740994"), true);
  assert.equal(cursor.accept("a-18446744073709551615"), true);
});

test("W4 blocked or failing storage falls back to memory, and junk in it is ignored", () => {
  const fail = () => { throw new Error("blocked"); };
  const blocked = load();
  Object.defineProperty(blocked, "sessionStorage", { get: fail });
  for (const storage of [undefined, null, { getItem: fail, setItem: fail, removeItem: fail }]) {
    const cursor = blocked.fwEventCursor.create({ url: "/s", storage });
    cursor.accept("a-1");
    cursor.commit();
    assert.equal(cursor.urlFor(), "/s?since=a-1");
    cursor.adopt(null);
    cursor.commit();
    assert.equal(cursor.urlFor(), "/s");
  }
  for (const junk of ["", "a", "a-", "a-1&x=2", "a-b-1", "-1"]) {
    assert.equal(blocked.fwEventCursor.create({ url: "/s", storage: tab({ [KEY]: junk }) }).urlFor(), "/s", junk);
  }
});

test("W5 a reopened stream asks for what it has not handled", async () => {
  const c = client({ storage: tab({ [KEY]: "a-4" }) });
  assert.equal(c.sources[0].url, "/v1/events/stream?since=a-4");
  c.change("run-1", "a-5");
  await c.run();
  c.sources[0].readyState = 2;
  c.sources[0].onerror();
  await c.run();
  assert.equal(c.sources[1].url, "/v1/events/stream?since=a-5");
});

test("W6 a replayed event is applied once", async () => {
  const c = client();
  c.change("run-1", "a-1");
  await c.run();
  c.change("run-1", "a-1");
  c.change("run-2", "a-2");
  await c.run();
  assert.deepEqual(c.batches.map(b => b.map(x => x.task_id)), [["run-1"], ["run-2"]]);
});

test("W7 each subscribed sequenced event moves the cursor and an idle heartbeat does not", async () => {
  const c = client();
  const names = ["thread_message_delta", "local_reading_updated", "heartbeat", "daemon_draining",
    "harness_prompt_started", "harness_prompt_finished"];
  for (const [i, name] of names.entries()) {
    const id = "a-" + (i + 1);
    c.sources[0].send(name, { transport: { cursor: id } }, id);
    await c.run();
    assert.equal(c.storage.map.get(KEY), "a-" + (i + 1), name);
  }
  // The browser repeats the last ID on events that carry none.
  c.sources[0].send("heartbeat", {}, "a-6");
  assert.equal(c.timers.length, 0);
  assert.equal(c.batches.length, 0);
  // The daemon owns the event list, so a new sequenced event must be added here too.
  const sse = fs.readFileSync(path.join(__dirname, "../rust/crates/fw-daemon/src/sse/events.rs"), "utf8");
  const eventName = sse.match(/^    pub fn event_name\([^{}]*\{([\s\S]*?)^    \}/m);
  assert.ok(eventName, "expected LiveEvent::event_name in sse/events.rs");
  const wire = [...eventName[1].matchAll(/=> "([^"]+)",/g)].map(m => m[1]);
  // Catalog drift is emitted by the daemon but has no delegate client listener.
  assert.deepEqual(wire.sort(), [...names, "delegate_state_changed", "model_catalog_drift"].sort());
});

// An idle keepalive as the browser delivers it: no transport, and the last ID it saw.
const keepalive = (source, staleId) =>
  source.send("heartbeat", { type: "heartbeat", timestamp: "2026-12-22T00:00:00Z" }, staleId);

test("W7a an idle heartbeat after an epoch reset does not bring the old epoch back", async () => {
  const c = client({ storage: tab({ [KEY]: "old-7" }), onResync: async () => {} });
  reset(c.sources[0], "new-3", "epoch_mismatch");
  keepalive(c.sources[0], "old-7");
  await c.run();
  assert.equal(c.storage.map.get(KEY), "new-3");
  keepalive(c.sources[0], "old-7");
  assert.equal(c.timers.length, 0);
  c.change("run-1", "new-4");
  await c.run();
  assert.deepEqual(c.batches.map(b => b[0].task_id), ["run-1"]);
  assert.equal(c.storage.map.get(KEY), "new-4");
});

test("W7b an idle heartbeat after a sequence_ahead reset does not hide later events", async () => {
  const c = client({ storage: tab({ [KEY]: "ep1-99" }), onResync: async () => {} });
  reset(c.sources[0], "ep1-5", "sequence_ahead");
  await c.run();
  assert.equal(c.storage.map.get(KEY), "ep1-5");
  keepalive(c.sources[0], "ep1-99");
  c.change("run-1", "ep1-6");
  await c.run();
  assert.deepEqual(c.batches.map(b => b[0].task_id), ["run-1"]);
  assert.equal(c.storage.map.get(KEY), "ep1-6");
});

test("W8 a reset runs one resync and moves the cursor only after it succeeded", async () => {
  let finish, resyncs = 0;
  const c = client({ storage: tab({ [KEY]: "a-1" }),
    onResync: () => { resyncs++; return new Promise(resolve => { finish = resolve; }); } });
  reset(c.sources[0], "a-9");
  c.change("old", "a-8");
  assert.equal(resyncs, 0);
  assert.deepEqual(c.timers.map(t => t.ms), [250]);
  await c.run();
  assert.equal(resyncs, 1);
  c.change("run-1", "a-10");
  await c.run();
  assert.deepEqual(c.batches.map(b => b[0].task_id), ["run-1"], "the resync covers events up to its cursor");
  assert.equal(c.storage.map.get(KEY), "a-1");
  finish();
  await settle();
  assert.equal(c.storage.map.get(KEY), "a-10");
});

test("W9 a failed resync keeps the old cursor and retries with backoff", async () => {
  let fail = true, resyncs = 0;
  const c = client({ storage: tab({ [KEY]: "a-1" }),
    onResync: async () => { resyncs++; if (fail) throw new Error("offline"); } });
  reset(c.sources[0], "b-3", "epoch_mismatch");
  for (const ms of [250, 5000, 10000, 20000, 40000, 60000, 60000]) {
    assert.deepEqual(c.timers.map(t => t.ms), [ms]);
    await c.run();
    assert.equal(c.storage.map.get(KEY), "a-1");
  }
  fail = false;
  await c.run();
  assert.equal(resyncs, 8);
  assert.equal(c.storage.map.get(KEY), "b-3");
  assert.equal(c.timers.length, 0);
});

test("W10 a reset during a resync runs another one before the cursor moves", async () => {
  const finish = [];
  const c = client({ onResync: () => new Promise(resolve => finish.push(resolve)) });
  reset(c.sources[0], "a-5");
  await c.run();
  reset(c.sources[0], "b-2");
  finish[0]();
  await settle();
  assert.equal(c.storage.map.size, 0);
  await c.run();
  assert.equal(finish.length, 2);
  finish[1]();
  await settle();
  assert.equal(c.storage.map.get(KEY), "b-2");
});

test("W11 a lagged reader resyncs and still accepts the replay it is owed", async () => {
  let resyncs = 0;
  const c = client({ storage: tab({ [KEY]: "a-3" }), onResync: async () => { resyncs++; } });
  c.sources[0].send("lagged", {});
  c.sources[0].send("resnapshot_required", { reason: "subscriber_lagged", current_cursor: "a-90", replay_truncated: false });
  await c.run();
  assert.equal(resyncs, 1);
  assert.equal(c.storage.map.get(KEY), "a-3");
  c.change("missed", "a-4");
  await c.run();
  assert.deepEqual(c.batches.map(b => b[0].task_id), ["missed"]);
  // Daemons without replay_truncated name the reason only.
  c.sources[0].send("resnapshot_required", { reason: "subscriber_lagged", current_cursor: "a-90" });
  await c.run();
  assert.equal(c.storage.map.get(KEY), "a-4");
});

test("W12 open requests are passed on without touching the cursor, and bad frames are dropped", async () => {
  const c = client();
  const payload = { type: "open_requests", approvals: { status: "ok", truncated: false, items: [] },
    secrets: { status: "ok", truncated: false, items: [{ request_id: "sec_1" }] } };
  for (const bad of ["not json", "null", "[]", {}, { approvals: { items: [] } }]) c.sources[0].send("open_requests", bad);
  c.sources[0].send("open_requests", payload, "a-9");
  assert.deepEqual(c.opened, [payload]);
  assert.equal(c.timers.length, 0);
  c.change("run-1", "a-1");
  await c.run();
  assert.equal(c.storage.map.get(KEY), "a-1");
});

test("W13 close stops timers and a late resync cannot move the cursor", async () => {
  let finish;
  const c = client({ onResync: () => new Promise(resolve => { finish = resolve; }) });
  const source = c.sources[0];
  reset(source, "a-5");
  await c.run();
  c.change("run-1", "a-6");
  c.stream.close();
  assert.equal(c.timers.length, 0);
  finish();
  await settle();
  reset(source, "a-7");
  source.send("delegate_state_changed", { task_id: "late", state: "running" }, "a-8");
  source.send("open_requests", { approvals: { items: [] }, secrets: { items: [] } });
  assert.deepEqual([c.timers.length, c.batches.length, c.opened.length, c.storage.map.size], [0, 0, 0, 0]);
});

function secretsPage(fetch, hidden = false) {
  const listeners = {};
  const document = { hidden, addEventListener: (name, fn) => { listeners[name] = fn; } };
  const window = { fetch, setTimeout };
  const source = read("t3_visuals_and_secrets.js").replaceAll('await import("./generated/v1-routes.js")',
    '({ V1_ROUTES: { getSecretsPending: "/pending" } })');
  vm.runInContext(source, vm.createContext({ window, document, fetch, Date }));
  return { document, poll: window.__fwPollPendingSecrets, show: () => { document.hidden = false; listeners.visibilitychange(); } };
}

test("W14 a reported secret prompt skips the poll gap and waits for a busy or hidden page", async () => {
  let reads = 0, release;
  const answer = () => ({ ok: true, json: async () => ({ ok: true, pending: [] }) });
  const page = secretsPage(async () => { reads++; return answer(); });
  await page.poll();
  await page.poll();
  assert.equal(reads, 1, "the periodic poll keeps its gap");
  await page.poll({ force: true });
  assert.equal(reads, 2);

  let busyReads = 0;
  const busy = secretsPage(() => { busyReads++; return new Promise(resolve => { release = () => resolve(answer()); }); });
  const first = busy.poll();
  await settle();
  busy.poll({ force: true });
  busy.poll({ force: true });
  release();
  await settle();
  assert.equal(busyReads, 2, "one more read covers every report");
  release();
  await first;

  let hiddenReads = 0;
  const hidden = secretsPage(async () => { hiddenReads++; return answer(); }, true);
  await hidden.poll();
  hidden.show();
  await settle();
  assert.equal(hiddenReads, 0, "a periodic poll is not owed later");
  hidden.document.hidden = true;
  await hidden.poll({ force: true });
  assert.equal(hiddenReads, 0);
  hidden.show();
  await settle();
  assert.equal(hiddenReads, 1);
});
