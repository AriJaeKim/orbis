"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const page = require("./support/web_page.cjs").dashboardPage();
const tick = () => new Promise(resolve => setImmediate(resolve));
const response = (data, status = 200) => ({ ok: status === 200, status, json: async () => data });

function section(start, end) {
  const i = page.indexOf(start), j = page.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return page.slice(i, j);
}

function fixture(t, html) {
  const dom = new JSDOM(html, { url: "https://orbis.test", runScripts: "outside-only" });
  t.after(() => dom.window.close());
  const win = dom.window;
  const run = source => vm.runInContext(source, dom.getInternalVMContext(), {
    filename: path.resolve(__dirname, "../web/index.html"),
    importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER
  });
  return { win, run };
}

const worker = state => ({ id: "worker", parent_thread_id: "parent", state });

async function streamFixture(t) {
  const { win, run } = fixture(t, '<div id="chatsThreadError"></div><main><div class="fw-chat-subagent-card" data-subagent-id="worker"></div></main>');
  const listeners = {}, timers = new Set(), lists = [], cards = [], published = [];
  const pending = new Map();
  const ready = Promise.withResolvers();
  const key = "orbis.events.cursor.v1";
  win.sessionStorage.setItem(key, "a-1");
  for (const name of ["thread_transcript", "event_stream_cursor", "delegate_events"]) {
    run(fs.readFileSync(path.resolve(__dirname, "../web/assets/" + name + ".js"), "utf8"));
  }
  const connect = win.fwDelegateEvents.connect;
  win.fwDelegateEvents.connect = opts => connect({
    ...opts, random: () => 1,
    setTimeout(fn, ms) { const timer = { fn, ms }; timers.add(timer); return timer; },
    clearTimeout(timer) { timers.delete(timer); },
    EventSource: class {
      constructor() { ready.resolve(); }
      addEventListener(name, handler) { listeners[name] = handler; }
      close() {}
    }
  });
  Object.assign(win, {
    AbortSignal, activeThreadId: "parent", allDelegates: [], delegatesLoadedOnce: false,
    activeFilter: "all", listEl: { hidden: true }, mainConsoleDefaultApplied: false,
    isDockedOrch: false, streamEl: win.document.querySelector("main"), currentT3: () => null,
    isInlineSubagent: d => d.state === "running",
    chatSubagentCard: d => win.fwThreadTranscript.subagentCard(d, d.state, "", () => {}),
    fwPanelReadsInvalidate(prefix) {
      for (const url of pending.keys()) if (url.startsWith(prefix)) pending.delete(url);
    },
    fwPanelRead(url) {
      if (pending.has(url)) return pending.get(url);
      const read = Promise.withResolvers();
      lists.push({ url, ...read });
      const result = read.promise.finally(() => { if (pending.get(url) === result) pending.delete(url); });
      pending.set(url, result);
      return result;
    },
    fetch(url) {
      const read = Promise.withResolvers();
      cards.push({ url, ...read });
      return read.promise;
    },
    __fwRefreshSidebarWorkers() { published.push(win.__fwAllDelegates[0]?.state); }
  });
  run(section("  function readHistory(signal,", "  function historyBar(") +
    section("  const THREAD_FETCH_TIMEOUT_MS =", "  function fetchThreads(force, reason)") +
    section("  const SUBAGENT_CLOCK_TICK_MS =", "  window.__fwCurrentT3 = currentT3;"));
  await ready.promise;
  t.after(() => win.__fwDelegateEventStream.close());
  function gap() {
    listeners.resnapshot_required({ data: JSON.stringify({ replay_truncated: true, current_cursor: "a-9" }) });
  }
  function fire(ms) {
    const timer = [...timers].find(timer => timer.ms === ms);
    assert.ok(timer, "expected timer at " + ms + "ms");
    timers.delete(timer);
    timer.fn();
  }
  return { win, gap, fire, lists, cards, published, timers, cursor: () => win.sessionStorage.getItem(key) };
}

test("a gap holds the resume cursor through a failed inline read and rejects the pre-gap poll", async t => {
  const { win, lists, cards, published, cursor, gap, fire } = await streamFixture(t);
  const old = win.pollDelegateList(false);
  gap();
  fire(250);
  await win.pollDelegateList(false);
  assert.equal(lists.length, 2, "the resync owns the list while it is pending");
  assert.equal(lists[1].url, "/v1/delegates?limit=100");
  lists[1].resolve({ data: { delegates: [worker("completed")] } });
  await tick();
  assert.equal(cards[0].url, "/v1/delegates/worker");
  assert.equal(cursor(), "a-1");
  cards[0].resolve(response(null, 503));
  await tick();
  assert.equal(cursor(), "a-1");
  assert.ok(win.streamEl.querySelector("[data-subagent-id]"));
  fire(5000);
  lists[2].resolve({ data: [worker("completed")] });
  await tick();
  assert.equal(cursor(), "a-1");
  cards[1].resolve(response({ delegate: worker("completed") }));
  await tick();
  assert.equal(cursor(), "a-9");
  assert.equal(win.streamEl.querySelector("[data-subagent-id]"), null);
  lists[0].resolve({ data: [worker("running")] });
  await old;
  assert.deepEqual(published, ["completed", "completed"]);
  assert.equal(win.allDelegates[0].state, "completed");
  assert.equal(win.__fwAllDelegates, win.allDelegates);
});

test("a rejected card read retries only while the same view owns it, including leave and return", async t => {
  const { win, lists, cards, cursor, gap, fire, timers } = await streamFixture(t);
  gap();
  fire(250);
  lists[0].resolve({ data: [] }); // the visible worker fell outside the capped list
  await tick();
  cards[0].reject(new Error("network lost"));
  await tick();
  assert.equal(cursor(), "a-1");
  fire(5000);
  lists[1].resolve({ data: [worker("running")] });
  await tick();
  win.dispatchEvent(new win.Event("fw:active-thread-changed"));
  cards[1].reject(new Error("old view"));
  await tick();
  assert.equal(cursor(), "a-9");
  assert.equal(timers.size, 0);
});

test("a gap invalidates the prior poll before debounce and waits for all recovered cards", async t => {
  const { win, lists, cards, published, cursor, gap, fire } = await streamFixture(t);
  const old = win.pollDelegateList(false);
  gap();
  const interim = win.pollDelegateList(false);
  assert.equal(lists.length, 2, "a poll during debounce must not rejoin the old read");
  lists[0].resolve({ data: [worker("running")] });
  await old;
  assert.deepEqual(published, []);
  fire(250);
  const other = { ...worker("running"), id: "next" };
  lists[2].resolve({ data: [worker("completed"), other] });
  await tick();
  cards[0].resolve(response(null, 404));
  await tick();
  assert.equal(cursor(), "a-1");
  cards[1].resolve(response({ delegate: other }));
  await tick();
  assert.equal(cursor(), "a-9");
  assert.deepEqual([...win.streamEl.children].map(el => el.dataset.subagentId), ["next"]);
  lists[1].resolve({ data: [worker("running")] });
  await interim;
  assert.deepEqual(published, ["completed"]);
});

test("a mismatched delegate response cannot acknowledge the gap or replace a different card", async t => {
  const { win, lists, cards, cursor, gap, fire } = await streamFixture(t);
  gap();
  fire(250);
  lists[0].resolve({ data: [worker("running")] });
  await tick();
  cards[0].resolve(response({ delegate: { ...worker("running"), id: "wrong" } }));
  await tick();
  assert.equal(cursor(), "a-1");
  assert.equal(win.streamEl.querySelector('[data-subagent-id="wrong"]'), null);
  fire(5000);
  lists[1].resolve({ data: [] });
  await tick();
  cards[1].resolve(response({ delegate: worker("completed") }));
  await tick();
  assert.equal(cursor(), "a-9");
});

test("a T3 snapshot failure keeps the cursor behind the gap until the active chat recovers", async t => {
  const { win, lists, cursor, gap, fire } = await streamFixture(t);
  const chat = { id: "t3", snapshot: "old" };
  const history = Promise.withResolvers();
  let painted;
  Object.assign(win, {
    currentT3: () => chat, srcTagEl: {}, t3Request: () => history.promise,
    paintNativeT3: (_, { tail }) => { painted = tail; }
  });
  win.eval(section("  async function refreshNativeT3(", "  function t3ExpandedMessage("));
  gap();
  fire(250);
  lists[0].resolve({ data: [] });
  await tick();
  assert.equal(cursor(), "a-1");
  history.reject(new Error("offline"));
  await tick();
  assert.equal(cursor(), "a-1");
  win.t3Request = async () => ({ id: "t3" });
  fire(5000);
  lists[1].resolve({ data: [] });
  await tick();
  assert.equal(painted.id, "t3");
  assert.equal(cursor(), "a-9");
});

test("successful status heartbeats cannot hide live failures or change snapshot age", async t => {
  const { win, run } = fixture(t, '<span id="liveRefreshAge"></span><div id="demoBrandBadge"></div>' +
    '<div id="fwTailscaleReconnectPill" hidden><span id="fwTailscaleReconnectAge"></span></div>');
  let now = 100000, offline = false;
  const events = [];
  win.Date.now = () => now;
  for (const name of ["fw:live-connected", "fw:live-disconnected"]) win.addEventListener(name, () => events.push(name));
  Object.assign(win, {
    $: id => win.document.getElementById(id), fwDemoActive: () => false, fwSyntheticSnapshot: () => false,
    isPollResponseStale: () => false, updateProGuideCountdown() {}, renderOverviewProviders() {}, renderGuardSettings() {},
    liveRenderFp: {}, hydrateFromLive(data) { run("liveData = " + JSON.stringify(data) + "; updateLiveHeaderStatus()"); },
    async fwPanelRead() { if (offline) throw Error("no telemetry"); return { data: { generated_at: now } }; },
    tracePollInFlight: false, current: () => true, pollPromptTrace: async () => {}, threadId: "", chatPromptId: "",
    lastWorkLivePollMs: 0, WORK_ACTIVITY_LIVE_INTERVAL_MS: 5000, AbortSignal,
    fetch: async url => response({ connected: true, url }), turn: {}, promptId: "", cModel: {}, cScope: {}, cRoute: {},
    cLiveStatus: {}, getLiveRoutingTelemetry: () => ({ routeChip: "Route" }), executionPhase: "", phaseBadge: {},
    thinkBody: {}, traceEvents: [], renderTasksList() {}, fmtTraceDuration() {}, fwWorkStartedAt: 0,
    latestWorkSnapshot: {}, fwStoreOwner: null, wrap: {}
  });
  run(section("  const LIVE_POLL_VISIBLE_MS =", "  let swimlaneZoom =") +
    section("  function updateLiveHeaderStatus()", "  function hydrateFromLive(") +
    section("  async function fetchLive(force)", "  function buildAuxFetchInit") +
    section("      async function pollLiveWorkActivity()", "      pollLiveWorkActivity();"));
  await win.fetchLive(false);
  offline = true;
  for (let i = 1; i <= 2; i++) {
    now += 15000;
    await win.pollLiveWorkActivity();
    assert.equal(win.__fwLastOrchStatus.url, "/v1/status");
    assert.equal(win.__fwLastOrchStatusAt, now);
    await win.fetchLive(false);
    assert.equal(win.__fwTailscaleOffline, i === 2);
    assert.equal(win.$("liveRefreshAge").textContent, i * 15 + "s");
  }
  await win.pollLiveWorkActivity();
  Object.assign(win, { demo: false, fwOnReconnect() {}, setStatus() {}, fwTimedRequest: (_, fn) => fn() });
  run(section("    const CHAT_STATUS_TIMEOUT_MS =", "    fwOnReconnect(() => refreshOrchLiveStatus"));
  now += 100;
  await win.refreshOrchLiveStatus("reconnect");
  assert.equal(win.__fwLastOrchStatusAt, now);
  assert.deepEqual(events, ["fw:live-connected", "fw:live-disconnected"]);
  assert.equal(win.$("fwTailscaleReconnectAge").textContent, "Cached 30s ago");
  assert.equal(win.$("demoBrandBadge").textContent, "CACHED");
  offline = false;
  await win.fetchLive(false);
  assert.equal(win.__fwTailscaleOffline, false);
  assert.equal(win.$("liveRefreshAge").textContent, "0s");
  assert.equal(events.at(-1), "fw:live-connected");
});

function colab(t) {
  const { win, run } = fixture(t, '<main></main><input type="checkbox" data-colab-always-active>' +
    '<select data-colab-limit><option>1</option><option>2</option></select>');
  const reads = [], saves = [], toasts = [];
  Object.assign(win, {
    __fwColabRuntime: { daily_cu_cap: 50, always_active: false, fleet: { max_concurrent_runtimes: 1 } },
    pid: "colab", puBody: win.document.querySelector("main"), showToast: msg => toasts.push(msg),
    fetch(url, init) {
      const call = { ...Promise.withResolvers(), url, init };
      (init.method === "PATCH" ? saves : reads).push(call);
      return call.promise;
    }
  });
  run(section("/* fw-colab-controls:begin */", "/* fw-colab-controls:end */") +
    section("// Show the daily cap confirmed by the daemon.", "// 2. Active Projects"));
  win.__fwBindColabControls(win.document);
  const find = selector => win.document.querySelector(selector);
  return { win, reads, saves, toasts, input: find("main input"), save: find("main button"),
    preset: n => find('[data-cu-val="' + n + '"]'), always: find("[data-colab-always-active]"), limit: find("[data-colab-limit]") };
}

test("the cap PATCH owns its submitted value across stale GETs, presets, clicks and Enter", async t => {
  const { win, reads, saves, toasts, input, save, preset } = colab(t);
  input.value = "99.8";
  save.click();
  assert.ok(save.disabled && input.disabled && preset(200).disabled);
  preset(200).dispatchEvent(new win.Event("click"));
  input.dispatchEvent(new win.KeyboardEvent("keydown", { key: "Enter" }));
  assert.equal(saves.length, 1);
  assert.equal(win.__fwColabStatusPromise, null);
  assert.equal(saves[0].url, "/v1/colab/settings");
  assert.deepEqual(JSON.parse(saves[0].init.body), { daily_cu_cap: 100 });
  await win.__fwRefreshColabStatus(true);
  assert.equal(reads.length, 1);
  saves[0].resolve(response({ daily_cu_cap: 100 }));
  await tick();
  reads[0].resolve(response({ daily_cu_cap: 25 }));
  await tick();
  assert.equal(win.__fwColabRuntime.daily_cu_cap, 100);
  assert.equal(input.value, "100");
  assert.ok(preset(100).classList.contains("is-active"));
  assert.equal(save.textContent, "Saved");
  assert.match(toasts.at(-1), /100 CU/);
  assert.ok(!save.disabled && !input.disabled && !preset(200).disabled);
});

test("a status read arriving mid-save cannot change confirmation, and a failed save unlocks a retry", async t => {
  const { win, reads, saves, input, save, preset } = colab(t);
  preset(500).click();
  reads[0].resolve(response({ daily_cu_cap: 25 }));
  await tick();
  assert.equal(input.value, "500");
  saves[0].resolve(response({ daily_cu_cap: 25 }));
  await tick();
  assert.equal(win.__fwColabRuntime.daily_cu_cap, 50);
  assert.equal(save.textContent, "Save");
  assert.equal(preset(50).classList.contains("is-active"), true);
  input.dispatchEvent(new win.KeyboardEvent("keydown", { key: "Enter" }));
  assert.equal(saves.length, 2);
  saves[1].resolve(response({ daily_cu_cap: 500 }));
  await tick();
  assert.equal(win.__fwColabRuntime.daily_cu_cap, 500);
});

test("dashboard setting changes invalidate older status reads and exclude concurrent saves", async t => {
  const { win, reads, saves, preset, always, limit } = colab(t);
  always.click();
  preset(200).click();
  limit.value = "2";
  limit.dispatchEvent(new win.Event("change"));
  assert.equal(saves.length, 1);
  assert.deepEqual(JSON.parse(saves[0].init.body), { always_active: true });
  saves[0].resolve(response({ always_active: true }));
  await tick();
  const fresh = win.__fwRefreshColabStatus(true);
  reads[0].resolve(response({ always_active: false }));
  await tick();
  assert.equal(win.__fwColabRuntime.always_active, true);
  assert.equal(win.__fwColabStatusFetching, true);
  limit.value = "2";
  limit.dispatchEvent(new win.Event("change"));
  saves[1].resolve(response({ fleet: { max_concurrent_runtimes: 2 } }));
  await tick();
  reads[1].resolve(response({ fleet: { max_concurrent_runtimes: 1 } }));
  await fresh;
  assert.equal(win.__fwColabRuntime.fleet.max_concurrent_runtimes, 2);
  assert.equal(win.__fwColabStatusFetching, false);
});
