const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const path = require("node:path");

const recovery = require("../web/assets/chats_delegate_recovery.js");
const gate = require("../web/assets/monitor_visibility_gate.js");

function fakeTimers() {
  let next = 1, clock = 1000;
  const timers = new Map();
  return {
    now: () => clock,
    setTimer: (fn, ms) => { const id = next++; timers.set(id, { fn, at: clock + ms, ms }); return id; },
    clearTimer: id => { timers.delete(id); },
    pending: () => [...timers.values()],
    async fire() {
      const [id, t] = [...timers.entries()][0];
      timers.delete(id); clock = t.at; t.fn();
      await new Promise(resolve => setImmediate(resolve));
    }
  };
}

class FakeEl {
  constructor() { this.hidden = true; this.dataset = {}; this.textContent = ""; this.disabled = false; this.handlers = {}; }
  addEventListener(type, fn) { this.handlers[type] = fn; }
  removeEventListener(type, fn) { if (this.handlers[type] === fn) delete this.handlers[type]; }
}

test("delegate recovery keeps stale results, backs off, and clears the banner on recovery", async () => {
  const timers = fakeTimers();
  let fail = true;
  const good = [{ id: "d1" }, { id: "d2" }];
  const events = [];
  const r = recovery.createDelegateRecovery({
    fetchDelegates: async () => { if (fail) throw new Error("HTTP 503"); return { delegates: good }; },
    onChange: (_, event) => events.push(event), ...timers
  });
  r.recordSuccess({ items: [{ id: "old" }] });
  assert.deepEqual(r.getItems(), [{ id: "old" }]);
  const banner = new FakeEl(), message = new FakeEl(), button = new FakeEl();
  const unbind = r.bindBanner({ banner, message, button });
  assert.equal(banner.hidden, true);

  r.recordFailure(new Error("HTTP 502"));
  let s = r.getState();
  assert.equal(s.failures, 1);
  assert.equal(s.stale, true);
  assert.deepEqual(s.items, [{ id: "old" }], "last-known list survives failure");
  assert.equal(banner.hidden, false);
  assert.equal(banner.dataset.stale, "true");
  assert.equal(message.textContent, "Delegate list unavailable (HTTP 502)" + recovery.DELEGATE_STALE_SUFFIX);
  assert.equal(button.textContent, recovery.DELEGATE_RETRY_LABEL);
  assert.equal(timers.pending()[0].ms, recovery.DELEGATE_RETRY_BASE_MS);

  await timers.fire();
  s = r.getState();
  assert.equal(s.failures, 2);
  assert.equal(timers.pending().length, 1, "only one backoff timer at a time");
  assert.equal(timers.pending()[0].ms, recovery.DELEGATE_RETRY_BASE_MS * recovery.DELEGATE_RETRY_FACTOR);
  assert.equal(message.textContent, "Delegate list unavailable (HTTP 503)" + recovery.DELEGATE_STALE_SUFFIX);

  fail = false;
  button.handlers.click();
  assert.equal(button.disabled, true);
  assert.equal(button.textContent, recovery.DELEGATE_RETRYING_LABEL);
  assert.equal(timers.pending().length, 0, "manual retry cancels the backoff timer");
  await new Promise(resolve => setImmediate(resolve));
  s = r.getState();
  assert.equal(s.failures, 0);
  assert.equal(s.stale, false);
  assert.equal(s.error, "");
  assert.deepEqual(s.items, good);
  assert.equal(banner.hidden, true);
  assert.equal(message.textContent, "");
  assert.equal(button.disabled, false);
  assert.equal(events.at(-1), recovery.STATE_EVENT_RECOVERED);
  unbind();
  assert.equal(button.handlers.click, undefined);
});

test("delegate retries coalesce, invalid payloads count as failures, and backoff caps", async () => {
  const timers = fakeTimers();
  let calls = 0, release;
  const r = recovery.createDelegateRecovery({
    fetchDelegates: () => { calls += 1; return new Promise(resolve => { release = resolve; }); }, ...timers
  });
  const a = r.retry(), b = r.retry();
  assert.equal(a, b);
  assert.equal(r.getState().retrying, true);
  await new Promise(resolve => setImmediate(resolve));
  release([{ id: "x" }, null]);
  const s = await a;
  assert.equal(calls, 1);
  assert.equal(s.failures, 1);
  assert.equal(s.stale, false, "never loaded, so nothing stale to show");
  assert.equal(s.error, "Invalid delegate list");
  assert.equal(recovery.retryDelayMs(1, 2000, 60000), 2000);
  assert.equal(recovery.retryDelayMs(3, 2000, 60000), 8000);
  assert.equal(recovery.retryDelayMs(50, 2000, 60000), 60000);
  assert.throws(() => recovery.normalizeDelegateItems({ delegates: "nope" }));
  assert.deepEqual(recovery.normalizeDelegateItems([{ a: 1 }]), [{ a: 1 }]);
  r.dispose();
  assert.equal(timers.pending().length, 0);
  assert.equal(r.recordFailure(new Error("late")).failures, 1, "disposed instance ignores updates");
});

test("monitor decision matches the index.html tick and stops on hidden pages", () => {
  const d = gate.decideMonitorTick;
  assert.deepEqual(d({ hidden: true, activeChat: { id: "c" }, consumers: 2 }),
    { loadList: false, refreshActiveChat: false, monitor: false, reason: gate.REASON_HIDDEN });
  const chat = d({ activeFilter: "all", listVisible: true, listScrollTop: 0, searchText: "", activeChat: { id: "c" } });
  assert.deepEqual(chat, { loadList: true, refreshActiveChat: true, monitor: true, reason: gate.REASON_ACTIVE_CHAT });
  assert.equal(d({ activeFilter: "t3", listVisible: true, listScrollTop: 40 }).loadList, false);
  assert.equal(d({ activeFilter: "t3", listVisible: true, searchText: " q " }).loadList, false);
  assert.equal(d({ activeFilter: "archived", listVisible: true }).loadList, false);
  assert.equal(d({ activeFilter: "all", listVisible: false }).loadList, false);
  assert.equal(d({ statusVisible: true }).reason, gate.REASON_STATUS_VISIBLE);
  assert.equal(d({ consumers: 1 }).reason, gate.REASON_CONSUMER);
  assert.deepEqual(d({}), { loadList: false, refreshActiveChat: false, monitor: false, reason: gate.REASON_IDLE });
});

test("monitor gate pauses timers while hidden, catches up on return, and tracks consumers", () => {
  const doc = { hidden: false, listeners: {},
    addEventListener(t, fn) { this.listeners[t] = fn; }, removeEventListener(t) { delete this.listeners[t]; } };
  const intervals = new Map();
  let nextId = 1;
  const calls = [];
  let ctx = { activeFilter: "running" };
  const g = gate.createMonitorVisibilityGate({
    document: doc, getContext: () => ctx,
    setInterval: (fn, ms) => { intervals.set(nextId, { fn, ms }); return nextId++; },
    clearInterval: id => intervals.delete(id),
    actions: {
      loadList: () => calls.push("list"),
      refreshActiveChat: chat => calls.push("chat:" + chat.id),
      monitor: () => { calls.push("monitor"); return Promise.reject(new Error("bridge down")); }
    }
  }).start();
  assert.equal(g.isRunning(), true);
  assert.equal([...intervals.values()][0].ms, gate.MONITOR_PERIOD_MS);

  g.tick();
  assert.deepEqual(calls, [], "idle tab with no consumers does not poll");
  const release = g.acquire(gate.CONSUMER_CONSOLE);
  g.setConsumer(gate.CONSUMER_RUNNING, false);
  assert.equal(g.consumerCount(), 1);
  g.tick();
  assert.deepEqual(calls, ["monitor"]);
  release();
  assert.equal(g.consumerCount(), 0);

  doc.hidden = true;
  doc.listeners[gate.VISIBILITY_EVENT]();
  assert.equal(g.isRunning(), false, "hidden tab clears its interval");
  assert.equal(g.tick().reason, gate.REASON_HIDDEN);
  assert.equal(g.stats().skippedHidden, 1);

  ctx = { activeFilter: "all", listVisible: true, activeChat: { id: "c9" } };
  calls.length = 0;
  doc.hidden = false;
  doc.listeners[gate.VISIBILITY_EVENT]();
  assert.equal(g.isRunning(), true);
  assert.deepEqual(calls, ["list", "chat:c9", "monitor"], "active chat refresh is preserved on return");
  assert.equal(intervals.size, 1, "no duplicate timers after resume");
  doc.listeners[gate.VISIBILITY_EVENT]();
  assert.equal(intervals.size, 1);

  g.stop();
  assert.equal(g.isRunning(), false);
  assert.equal(doc.listeners[gate.VISIBILITY_EVENT], undefined);
});

test("delegate banner never shows raw exception text, only a generic message and HTTP status", () => {
  const leak = "GET https://host/v1/delegates?token=sekret123&key=abc failed: Bearer sekret123";
  const r = recovery.createDelegateRecovery({ fetchDelegates: () => [], autoRetry: false });
  const banner = new FakeEl(), message = new FakeEl(), button = new FakeEl();
  r.bindBanner({ banner, message, button });
  r.recordFailure(Object.assign(new Error(leak), { status: 503 }));
  assert.equal(message.textContent, "Delegate list unavailable (HTTP 503)");
  assert.equal(r.getState().error, "Delegate list unavailable (HTTP 503)");
  for (const e of [new Error("HTTP 401 " + leak), { response: { status: 401 }, message: leak }])
    assert.equal(recovery.errorText(e), "Delegate list unavailable (HTTP 401)");
  for (const e of [new Error(leak), "token=abc", null, { status: 42, message: leak }])
    assert.equal(recovery.errorText(e), "Delegate list unavailable");
  assert.doesNotMatch(message.textContent + r.bannerState().text, /token|sekret|Bearer|https?:/);
  r.dispose();
});

test("nested-array delegate items are malformed and never replace stale data or signal recovery", () => {
  const r = recovery.createDelegateRecovery({ fetchDelegates: () => [], autoRetry: false });
  const events = [];
  r.subscribe((_, ev) => events.push(ev));
  r.recordSuccess([{ id: "good" }]);
  r.recordFailure(new Error("boom"));
  for (const bad of [[[]], { delegates: [[{ id: "x" }]] }, [{ id: "a" }, []], [1], ["s"]]) {
    assert.throws(() => recovery.normalizeDelegateItems(bad), /Invalid delegate list/);
    const s = r.recordSuccess(bad);
    assert.deepEqual(s.items, [{ id: "good" }], "stale list kept");
    assert.equal(s.stale, true);
    assert.equal(s.error, "Invalid delegate list");
  }
  assert.ok(!events.includes(recovery.STATE_EVENT_RECOVERED), "malformed payload never signals recovery");
  assert.equal(r.recordSuccess([{ id: "new" }]).failures, 0);
  assert.equal(events.at(-1), recovery.STATE_EVENT_RECOVERED);
  r.dispose();
});

test("an outage shows its retries, and an unread count is unknown rather than 0", () => {
  const at = Date.UTC(2026, 0, 2, 3, 4, 5);
  const view = { state: "waiting", attempts_used: 2, max_attempts: 7, next_attempt_at_ms: at, parked: false };
  assert.equal(recovery.outageText(view),
    "Provider outage: waiting to retry at " + new Date(at).toLocaleTimeString() + " · retries used: 2 of 7");
  assert.match(recovery.outageText({ ...view, state: "retrying" }), /retrying now · retries used: 2 of 7$/);
  assert.match(recovery.outageText({ ...view, state: "parked", attempts_used: 7 }), /stopped · retries used: 7 of 7$/);
  const unread = recovery.outageText({ state: "unknown", attempts_used: null, max_attempts: 7, next_attempt_at_ms: null, parked: null });
  assert.equal(unread, "Provider outage: status unknown · retries used: unknown of 7");
  assert.equal(recovery.outageText(undefined), "");
});

test("monitor consumers are reference-counted per acquisition", () => {
  const g = gate.createMonitorVisibilityGate({ document: { hidden: false }, setInterval: () => 1, clearInterval() {} });
  const a = g.acquire(gate.CONSUMER_CONSOLE), b = g.acquire(gate.CONSUMER_CONSOLE);
  assert.equal(g.consumerCount(), 1);
  a();
  a();
  assert.equal(g.consumerCount(), 1, "second holder (and a double release) keeps monitoring on");
  assert.equal(g.tick().reason, gate.REASON_CONSUMER);
  b();
  assert.equal(g.consumerCount(), 0);
  assert.equal(g.tick().reason, gate.REASON_IDLE);
  g.setConsumer(gate.CONSUMER_RUNNING, true);
  const c = g.acquire(gate.CONSUMER_RUNNING);
  c();
  assert.equal(g.consumerCount(), 1, "release does not clear an explicit setConsumer flag");
});

test("both modules load as browser scripts and stay within the wiring budget", () => {
  for (const [file, global] of [["chats_delegate_recovery.js", "FwChatsDelegateRecovery"],
    ["monitor_visibility_gate.js", "FwMonitorVisibilityGate"]]) {
    const src = fs.readFileSync(path.join(__dirname, "..", "web", "assets", file), "utf8");
    assert.ok(src.split("\n").length <= 250, file + " exceeds 250 lines");
    const sandbox = {};
    sandbox.globalThis = sandbox;
    vm.runInNewContext(src, sandbox);
    assert.equal(typeof sandbox[global], "object", file + " exposes " + global);
  }
  const hidden = { hidden: true, addEventListener() {}, removeEventListener() {} };
  let armed = 0;
  gate.createMonitorVisibilityGate({ document: hidden, setInterval: () => { armed += 1; return 1; } }).start();
  assert.equal(armed, 0, "a page that starts hidden never arms the poll");
});
