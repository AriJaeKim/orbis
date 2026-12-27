"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { section, fixture, tick, response, worker, streamFixture, historyFixture, switchingThread, returningToPagedThread } = require("./support/web_telemetry.cjs");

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
  const quotaStates = [];
  const events = [];
  win.Date.now = () => now;
  for (const name of ["fw:live-connected", "fw:live-disconnected"]) win.addEventListener(name, () => events.push(name));
  Object.assign(win, {
    $: id => win.document.getElementById(id), fwDemoActive: () => false, fwSyntheticSnapshot: () => false,
    isPollResponseStale: () => false, renderMaximizeUsage() { quotaStates.push(run("quotaOnHold")); }, updateProGuideCountdown() {}, renderOverviewProviders() {}, renderGuardSettings() {},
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
    assert.equal(win.__fwMarkLiveHeartbeat.at, now);
    await win.fetchLive(false);
    assert.equal(win.__fwTailscaleOffline, i === 2);
    assert.equal(win.$("liveRefreshAge").textContent, i * 15 + "s");
  }
  await win.pollLiveWorkActivity();
  Object.assign(win, { demo: false, fwOnReconnect() {}, setStatus() {}, fwTimedRequest: (_, fn) => fn() });
  run(section("    const CHAT_STATUS_TIMEOUT_MS =", "    fwOnReconnect(() => refreshOrchLiveStatus"));
  now += 100;
  await win.refreshOrchLiveStatus("reconnect");
  assert.equal(win.__fwMarkLiveHeartbeat.at, now);
  assert.deepEqual(events, ["fw:live-connected", "fw:live-disconnected"]);
  assert.equal(win.$("fwTailscaleReconnectAge").textContent, "Cached 30s ago");
  assert.equal(win.$("demoBrandBadge").textContent, "CACHED");
  offline = false;
  await win.fetchLive(false);
  assert.equal(win.__fwTailscaleOffline, false);
  assert.equal(win.$("liveRefreshAge").textContent, "0s");
  assert.equal(events.at(-1), "fw:live-connected");
  assert.deepEqual(quotaStates, [false, true, false]);
});

function colab(t) {
  const { win, run } = fixture(t, '<main></main><input type="checkbox" data-colab-always-active>' +
    '<select data-colab-limit><option>1</option><option>2</option></select>');
  const reads = [], saves = [], toasts = [];
  Object.assign(win, {
    __fwColabRuntime: { daily_cu_cap: 50, always_active: false, fleet: { max_concurrent_runtimes: 1 } },
    pid: "colab", puBody: win.document.querySelector("main"), showToast: msg => toasts.push(msg),
    fetch(url, init) {
      if (url === "/v1/colab/probe") return Promise.resolve(response({ status: "running", always_active: false }));
      if (url === "/v1/colab/pacing" || url === "/v1/local-llm/status") return Promise.resolve(response({}));
      const call = { ...Promise.withResolvers(), url, init };
      (init.method === "PATCH" ? saves : reads).push(call);
      return call.promise;
    }
  });
  const boot = "assets/boot_requests.js";
  run(fs.readFileSync(path.resolve(__dirname, "../web", boot), "utf8"), boot);
  run(section("  function escapeHtml(val) {", "  const state = {") +
    section("async function fwTimedRequest(", "const HTTP_UNAUTHORIZED =") +
    section("  window.fwColabSettings = {", "  let swimlaneZoom =") +
    section("/* fw-colab-controls:begin */", "/* fw-colab-controls:end */") +
    section("// Show the daily cap confirmed by the daemon.", "// 2. Active Projects"));
  win.__fwBindColabControls(win.document);
  const find = selector => win.document.querySelector(selector);
  function reopen() {
    win.puBody.replaceChildren();
    run(section("// Show the daily cap confirmed by the daemon.", "// 2. Active Projects"));
    return win.puBody;
  }
  return { win, run, reads, saves, toasts, reopen, input: find("main input"), save: find("main button"),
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

test("same-thread pagination retains ownership of a failed recovery and its retry", async t => {
  const { win, gap, lists, cards, fire, history, thread, message, find, cursor } = await historyFixture(t);
  gap();
  fire(250);
  lists[0].resolve({ data: [worker("completed")] });
  await tick();
  const loading = win.loadThread("parent", null, null, { silent: true, cursor: "older", prependTo: [message] });
  history.resolve(response({ thread, messages: [{ ...message, id: "old", content: "Older" }] }));
  await loading;
  assert.equal(find("article").textContent, "Older");
  cards[0].resolve(response(null, 503));
  await tick();
  assert.equal(cursor(), "a-1");
  fire(5000);
  lists[1].resolve({ data: [worker("completed")] });
  await tick();
  cards[1].resolve(response({ delegate: worker("completed") }));
  await tick();
  assert.equal(find(".fw-chat-subagent-card"), null);
  assert.equal(find(".fw-subthreads-running").hidden, true);
  assert.equal(cursor(), "a-9");
});

test("an expired page reloads the latest messages without releasing a failed gap recovery", async t => {
  const { win, gap, lists, cards, fire, requests, thread, message, find, cursor } = await historyFixture(t);
  gap();
  fire(250);
  lists[0].resolve({ data: [worker("completed")] });
  await tick();
  const loading = win.loadThread("parent", null, null, { cursor: "expired", prependTo: [message] });
  requests[0].resolve(response(null, 409));
  await tick();
  assert.equal(requests[1].url, "/v1/threads/parent?max_bytes=786432");
  requests[1].resolve(response({ thread, messages: [{ ...message, content: "Latest" }] }));
  await loading;
  assert.equal(find("article").textContent, "Latest");
  cards[0].resolve(response(null, 503));
  await tick();
  assert.equal(cursor(), "a-1");
  assert.equal(requests[0].signal, requests[1].signal);
  fire(5000);
  lists[1].resolve({ data: [worker("completed")] });
  await tick();
  cards[1].resolve(response({ delegate: worker("completed") }));
  await tick();
  assert.equal(find(".fw-chat-subagent-card"), null);
  assert.equal(find(".fw-subthreads-running").hidden, true);
  assert.equal(cursor(), "a-9");
});

for (const change of ["child event", "gap"]) {
  test("a " + change + " while switching threads loads a complete, current tray under the original deadline", async t => {
    const { win, gap, lists, cards, fire, requests, message, find } = await historyFixture(t);
    const child = { ...worker("running"), id: "new-child", parent_thread_id: "next" };
    const sibling = { ...child, id: "sibling", state: "completed" };
    const loading = win.loadThread("next");
    if (change === "gap") {
      gap();
      fire(250);
      lists[0].resolve({ data: [] });
    } else {
      win.__fwOnDelegateEvents([{ task_id: child.id, parent_thread_id: "next" }]);
      await tick();
      cards[0].resolve(response({ delegate: child }));
    }
    await tick();
    const snapshot = { thread: { id: "next" }, messages: [message] };
    requests[0].resolve(response({ ...snapshot, delegates: [sibling] }));
    await tick();
    assert.equal(requests.length, 2);
    assert.equal(requests[1].url, requests[0].url);
    assert.equal(requests[1].signal, requests[0].signal);
    requests[1].resolve(response({ ...snapshot, delegates: [child, sibling], subthread_total: 2, subthread_running: 1 }));
    await loading;
    assert.equal(find(".fw-chat-subagent-card").dataset.subagentId, "new-child");
    assert.equal(find(".fw-subthreads-tray").dataset.threadId, "next");
    assert.equal(find(".fw-subthreads-tray").hidden, false);
    assert.equal(find(".fw-subthreads-count").textContent, "2");
    assert.equal(find(".fw-subthreads-running").textContent, "1 running");
    find(".fw-subthreads-toggle").click();
    assert.ok(find('.fw-subthreads-row[data-subagent-id="sibling"]'));
    assert.equal(find('[data-subagent-id="worker"]'), null);
  });
}

for (const failure of ["timeout", "HTTP error", "malformed response"]) {
  test("a switched thread keeps the first valid transcript when a child event triggers a reread that ends in " + failure, async t => {
    const { win, requests, cards, message, find } = await historyFixture(t);
    let expire;
    const timer = win.setTimeout;
    win.setTimeout = (fn, ms) => {
      if (ms === 1234) { expire = fn; return 1234; }
      return timer(fn, ms);
    };
    const loading = win.loadThread("next", null, null, { timeoutMs: 1234 });
    const child = { ...worker("running"), parent_thread_id: "next", id: "new-child" };
    win.__fwOnDelegateEvents([{ task_id: child.id }]);
    await tick();
    cards[0].resolve(response({ delegate: child }));
    await tick();
    requests[0].resolve(response({ thread: { id: "next" }, messages: [message], delegates: [worker("running")] }));
    await tick();
    assert.equal(requests.length, 2);
    if (failure === "timeout") {
      expire();
      assert.equal(requests[1].signal.aborted, true);
    } else requests[1].resolve(failure === "HTTP error" ? response(null, 503) : response({}));
    await tick();
    assert.equal(find("article")?.textContent, "Recent");
    await loading;
    assert.match(find(".fw-delegates-unavailable").textContent, /unavailable/i);
    assert.equal(find(".fw-thread-load-error"), null);
    assert.equal(find(".fw-chat-subagent-card").dataset.subagentId, "new-child");
    assert.equal(find(".fw-subthreads-count").textContent, "1");
    requests[1].resolve(response({ thread: { id: "next" }, messages: [{ ...message, content: "Late" }] }));
    await tick();
    assert.equal(find("article").textContent, "Recent");
  });
}

for (const late of [false, true]) for (const reread of [false, true]) {
  const kind = late ? "an outstanding older page" : "cached older pages";
  test((reread ? "a successful gap reread" : "valid history") + " discards " + kind + " from a detached tray", async t => {
    const { requests, message, thread, find, gap, page, older, returning } = await returningToPagedThread(t, late);
    if (reread) {
      gap();
      requests[1].resolve(response({ thread, messages: [message], delegates: older.agents }));
      await tick();
    }
    requests.at(-1).resolve(response({ thread, messages: [message], delegates: [worker("completed")],
      subthread_total: 1, subthread_running: 0 }));
    await returning;
    if (late) { page.resolve(older); await tick(); }
    assert.equal(requests.length, reread ? 3 : 2);
    assert.equal(find(".fw-delegates-unavailable"), null);
    assert.equal(find(".fw-subthreads-count").textContent, "1");
    assert.equal(find(".fw-subthreads-running").hidden, true);
    assert.equal(find('[data-subagent-id="pre-gap"]'), null);
    assert.ok(find('.fw-subthreads-row[data-subagent-id="worker"]'));
  });
}

for (const late of [false, true]) for (const live of [false, true]) {
  const kind = late ? "an outstanding older page" : "cached older pages";
  test("returning across a gap discards " + kind + (live ? " with a verified child" : " with no live children"), async t => {
    const { win, gap, fire, lists, cards, requests, message, thread, find, cursor, page, older, returning } = await returningToPagedThread(t, late);
    gap();
    requests[1].resolve(response({ thread, messages: [message] }));
    await tick();
    gap();
    fire(250);
    const verified = { ...worker("running"), id: "verified" };
    lists[0].resolve({ data: live ? [verified] : [] });
    await tick();
    if (live) {
      cards[0].resolve(response({ delegate: verified }));
      await tick();
      assert.equal(find(".fw-subthreads-count").textContent, "1", "the live update must not remount the stale page");
    }
    assert.equal(cursor(), "a-9");
    requests[2].resolve(response({ thread, messages: [message], delegates: older.agents }));
    await returning;
    if (late) { page.resolve(older); await tick(); }
    assert.match(find(".fw-delegates-unavailable").textContent, /unavailable/i);
    assert.equal(find(".fw-subthreads-count").textContent, live ? "1" : "0");
    assert.equal(find(".fw-subthreads-running").textContent, live ? "1 running" : "");
    assert.equal(find(".fw-subthreads-more").hidden, true);
    assert.deepEqual([...win.streamEl.querySelectorAll(".fw-subthreads-row")].map(row => row.dataset.subagentId), live ? ["verified"] : []);
    assert.equal(find(".fw-chat-subagent-card")?.dataset.subagentId, live ? "verified" : undefined);
  });
}

test("a worker spawned during a bounded reread adds to its snapshot even if it finishes before paint", async t => {
  const { win, requests, cards, message, find, loading, child, change } = await switchingThread(t);
  const at = Date.parse("2026-12-27T01:00:00Z");
  win.Date.now = () => at;
  await change("first", "completed");
  requests[0].resolve(response({ thread: { id: "next" }, messages: [message] }));
  await tick();
  win.Date.now = () => at + 3000;
  win.__fwOnDelegateEvents([{ task_id: "fast" }]);
  await tick();
  cards.at(-1).resolve(response({ delegate: { ...child("fast", "completed"), started_at: new Date(at + 1000).toISOString() } }));
  await tick();
  requests[1].resolve(response({ thread: { id: "next" }, messages: [message], delegates: [child("first", "completed")],
    subthread_total: 4, subthread_running: 1, subthreads_next_cursor: "more" }));
  await loading;
  assert.equal(find(".fw-subthreads-count").textContent, "5");
  assert.equal(find(".fw-subthreads-running").textContent, "1 running");
});

for (const valid of [true, false]) {
  test("a gap during the " + (valid ? "successful" : "failed") + " reread replays only post-gap children", async t => {
    const { win, gap, fire, lists, cards, requests, message, cursor, loading, child, change, find } = await switchingThread(t);
    await change("first", "completed");
    requests[0].resolve(response({ thread: { id: "next" }, messages: [message] }));
    await tick();
    await change("during", "completed");
    gap();
    fire(250);
    lists[0].resolve({ data: [child("finished", "completed"), child("verified")] });
    await tick();
    assert.equal(cards.at(-1).url, "/v1/delegates/verified");
    cards.at(-1).resolve(response({ delegate: child("verified") }));
    await tick();
    assert.equal(cursor(), "a-9");
    requests[1].resolve(valid ? response({ thread: { id: "next" }, messages: [{ ...message, content: "Latest" }],
      delegates: [child("finished")], subthread_total: 6, subthread_running: 6, subthreads_next_cursor: "stale" })
      : response(null, 503));
    await loading;
    assert.equal(find("article").textContent, valid ? "Latest" : "Recent");
    assert.match(find(".fw-delegates-unavailable").textContent, /unavailable/i);
    assert.equal(find(".fw-subthreads-count").textContent, "1");
    assert.equal(find(".fw-subthreads-running").textContent, "1 running");
    assert.equal(find(".fw-chat-subagent-card").dataset.subagentId, "verified");
    find(".fw-subthreads-toggle").click();
    assert.equal(find(".fw-subthreads-more").hidden, true);
    assert.deepEqual([...win.streamEl.querySelectorAll(".fw-subthreads-row")].map(row => row.dataset.subagentId), ["verified"]);
    assert.equal(requests.length, 2);
  });
}

for (const flag of ["delegates_unavailable", "subagents_unavailable"]) {
  test(flag + " on a reread keeps verified children and lets newer changes win", async t => {
    const { requests, message, loading, change, find } = await switchingThread(t);
    await change("retained", "running");
    await change("updated", "running");
    requests[0].resolve(response({ thread: { id: "next" }, messages: [message] }));
    await tick();
    await change("updated", "completed");
    requests[1].resolve(response({ thread: { id: "next" }, messages: [{ ...message, content: "Latest" }], [flag]: true }));
    await loading;
    assert.equal(find("article").textContent, "Latest");
    assert.match(find(".fw-delegates-unavailable").textContent, /unavailable/i);
    assert.equal(find(".fw-subthreads-count").textContent, "2");
    assert.equal(find(".fw-subthreads-running").textContent, "1 running");
    assert.equal(find(".fw-chat-subagent-card").dataset.subagentId, "retained");
    find(".fw-subthreads-toggle").click();
    assert.ok(find('.fw-subthreads-row[data-subagent-id="updated"]'));
  });
}

test("a gap before the reread retires earlier verified children when the delegate list is unavailable", async t => {
  const { requests, message, loading, change, gap, find } = await switchingThread(t);
  await change("before", "running");
  gap();
  await change("after", "running");
  requests[0].resolve(response({ thread: { id: "next" }, messages: [message] }));
  await tick();
  requests[1].resolve(response({ thread: { id: "next" }, messages: [message], delegates_unavailable: true }));
  await loading;
  assert.equal(find(".fw-subthreads-count").textContent, "1");
  assert.equal(find(".fw-chat-subagent-card").dataset.subagentId, "after");
  assert.equal(find('[data-subagent-id="before"]'), null);
});

test("continuous child events during a switch reconcile the one reread without starving history", async t => {
  const { win, requests, message, loading, child, change, find } = await switchingThread(t);
  await change("first", "running");
  requests[0].resolve(response({ thread: { id: "next" }, messages: [message] }));
  await tick();
  await change("finishing", "running");
  await change("new", "running");
  await change("finishing", "completed");
  await change("removed", null);
  requests[1].resolve(response({ thread: { id: "next" }, messages: [{ ...message, content: "Second" }],
    delegates: [child("first", "completed"), child("finishing"), child("removed"), child("sibling")],
    subthread_total: 4, subthread_running: 3 }));
  await tick();
  assert.equal(requests.length, 2);
  await loading;
  assert.equal(find("article").textContent, "Second");
  assert.equal(find(".fw-subthreads-count").textContent, "4");
  assert.equal(find(".fw-subthreads-running").textContent, "2 running");
  assert.deepEqual([...win.streamEl.querySelectorAll(".fw-chat-subagent-card")].map(c => c.dataset.subagentId).sort(), ["new", "sibling"]);
  find(".fw-subthreads-toggle").click();
  assert.ok(find('[data-subagent-id="finishing"]'));
  assert.ok(find('[data-subagent-id="first"]'));
  assert.equal(find('[data-subagent-id="removed"]'), null);
});

test("switching again aborts a superseded history reread and ignores its late response", async t => {
  const { win, gap, requests, message, find } = await historyFixture(t);
  const first = win.loadThread("next");
  gap();
  requests[0].resolve(response({ thread: { id: "next" }, messages: [message] }));
  await tick();
  const second = win.loadThread("final");
  assert.equal(requests[1].signal.aborted, true);
  requests[2].resolve(response({ thread: { id: "final" }, messages: [{ ...message, content: "Final" }] }));
  await second;
  requests[1].resolve(response({ thread: { id: "next" }, messages: [message], delegates: [worker("running")] }));
  await first;
  assert.equal(find("article").textContent, "Final");
  assert.equal(find(".fw-subthreads-tray").dataset.threadId, "final");
  assert.equal(find(".fw-chat-subagent-card"), null);
});

test("live upsert of an off-list child keeps the older subthreads button and cursor", async t => {
  const { win, find, cards } = await historyFixture(t);
  const cursors = [];
  const opts = win.subthreadTrayOptions(false, { total: 2, next: "page-2", older: async cursor => {
    cursors.push(cursor);
    return { agents: [{ ...worker("completed"), id: "older" }] };
  } });
  win.fwSubthreadsTray.render(win.streamEl, "parent", [worker("running")], opts);
  find(".fw-subthreads-toggle").click();
  win.__fwOnDelegateEvents([{ task_id: "new", parent_thread_id: "parent" }]);
  await tick();
  cards[0].resolve(response({ delegate: { ...worker("running"), id: "new" } }));
  await tick();
  const more = find(".fw-subthreads-more");
  assert.equal(more.hidden, false);
  more.click();
  await tick();
  assert.deepEqual(cursors, ["page-2"]);
  assert.ok(find('[data-subagent-id="older"]'));
  assert.equal(more.hidden, true);
});

for (const late of [false, true]) {
  test("an off-list completion keeps 121 workers and 120 running with " + (late ? "late" : "fresh") + " page counts", async t => {
    const { win, requests, message, cards, find } = await historyFixture(t);
    const agents = Array.from({ length: 120 }, (_, i) => ({ ...worker("running"), id: "child-" + i }));
    const loading = win.loadThread("parent");
    requests[0].resolve(response({ thread: { id: "parent" }, messages: [message], delegates: agents,
      subthread_total: 121, subthread_running: 121, subthreads_next_cursor: "older" }));
    await loading;
    const counts = () => [find(".fw-subthreads-count").textContent, find(".fw-subthreads-running").textContent];
    assert.deepEqual(counts(), ["121", "121 running"]);
    find(".fw-subthreads-toggle").click();
    const more = find(".fw-subthreads-more");
    if (late) more.click();
    win.__fwOnDelegateEvents([{ task_id: "off-list" }]);
    await tick();
    const finished = { ...worker("completed"), id: "off-list" };
    cards[0].resolve(response({ delegate: finished }));
    await tick();
    assert.deepEqual(counts(), ["121", "120 running"]);
    if (!late) more.click();
    assert.match(requests[1].url, /subthreads_cursor=older/);
    requests[1].resolve(response({ delegates: [late ? { ...finished, state: "running" } : finished],
      subthread_total: late ? 122 : 121, subthread_running: late ? 121 : 120 }));
    await tick();
    assert.deepEqual(counts(), ["121", "120 running"]);
    assert.ok(find('[data-subagent-id="off-list"]'));
    assert.equal(more.hidden, true);
  });
}

test("a newly spawned worker increases the total when all unloaded children were finished", async t => {
  const { win, requests, message, cards, find } = await historyFixture(t);
  const loading = win.loadThread("parent");
  requests[0].resolve(response({ thread: { id: "parent" }, messages: [message], delegates: [worker("running")],
    subthread_total: 5, subthread_running: 1, subthreads_next_cursor: "older" }));
  await loading;
  for (const state of ["running", "running", "completed"]) {
    win.__fwOnDelegateEvents([{ task_id: "spawned" }]);
    await tick();
    cards.at(-1).resolve(response({ delegate: { ...worker(state), id: "spawned" } }));
    await tick();
    assert.equal(find(".fw-subthreads-count").textContent, "6");
    assert.equal(find(".fw-subthreads-running").textContent, state === "running" ? "2 running" : "1 running");
  }
});

test("an off-list completion consumes one of 121 running workers when 120 of 122 are loaded", async t => {
  const { win, requests, message, cards, find } = await historyFixture(t);
  const loading = win.loadThread("parent");
  const agents = Array.from({ length: 120 }, (_, i) => ({ ...worker("running"), id: "child-" + i }));
  requests[0].resolve(response({ thread: { id: "parent" }, messages: [message], delegates: agents,
    subthread_total: 122, subthread_running: 121, subthreads_next_cursor: "older" }));
  await loading;
  find(".fw-subthreads-toggle").click();
  find(".fw-subthreads-more").click();
  win.__fwOnDelegateEvents([{ task_id: "off-list" }]);
  await tick();
  cards[0].resolve(response({ delegate: { ...worker("completed"), id: "off-list" } }));
  await tick();
  assert.equal(find(".fw-subthreads-count").textContent, "122");
  assert.equal(find(".fw-subthreads-running").textContent, "120 running");
  requests[1].resolve(response({ delegates: [{ ...worker("running"), id: "off-list" }, { ...worker("completed"), id: "older" }],
    subthread_total: 122, subthread_running: 121 }));
  await tick();
  assert.equal(find(".fw-subthreads-running").textContent, "120 running");
  assert.equal(find(".fw-subthreads-count").textContent, "122");
});

test("reconciled page counts cannot retain an unlisted runner after every worker is visible", async t => {
  const { win, requests, message, find } = await historyFixture(t);
  const loading = win.loadThread("parent");
  requests[0].resolve(response({ thread: { id: "parent" }, messages: [message], delegates: [worker("running")],
    subthread_total: 3, subthread_running: 2, subthreads_next_cursor: "older" }));
  await loading;
  find(".fw-subthreads-toggle").click();
  const more = find(".fw-subthreads-more");
  more.click();
  requests[1].resolve(response({ delegates: ["a", "b"].map(id => ({ ...worker("completed"), id })),
    subthread_total: 3, subthread_running: 2, subthreads_next_cursor: "oldest" }));
  await tick();
  assert.equal(find(".fw-subthreads-running").textContent, "1 running");
  more.click();
  requests[2].resolve(response({ delegates: [], subthread_total: 4 }));
  await tick();
  assert.equal(find(".fw-subthreads-count").textContent, "4");
  assert.equal(find(".fw-subthreads-running").textContent, "1 running");
});

test("a fresh older page corrects the thread's total and unlisted running count", async t => {
  const { win, requests, message, find } = await historyFixture(t);
  const loading = win.loadThread("parent");
  requests[0].resolve(response({ thread: { id: "parent" }, messages: [message], delegates: [worker("running")],
    subthread_total: 12, subthread_running: 6, subthreads_next_cursor: "page-2" }));
  await loading;
  find(".fw-subthreads-toggle").click();
  find(".fw-subthreads-more").click();
  requests[1].resolve(response({ delegates: [{ ...worker("completed"), id: "two" }],
    subthread_total: 8, subthread_running: 3, subthreads_next_cursor: "page-3" }));
  await tick();
  assert.equal(find(".fw-subthreads-count").textContent, "8");
  assert.equal(find(".fw-subthreads-running").textContent, "3 running");
  assert.equal(find(".fw-subthreads-more").hidden, false);
});

test("late pre-gap history can update messages but cannot resurrect a recovered running child", async t => {
  const { win, gap, lists, cards, fire, history, thread, message, find, cursor } = await historyFixture(t);
  const loading = win.loadThread("parent", null, null, { silent: true });
  gap();
  fire(250);
  lists[0].resolve({ data: [worker("completed")] });
  await tick();
  cards[0].resolve(response({ delegate: worker("completed") }));
  await tick();
  assert.equal(cursor(), "a-9");
  history.resolve(response({ thread, messages: [{ ...message, content: "Updated history" }],
    delegates: [worker("running")], subthread_total: 7, subthread_running: 7 }));
  await loading;
  assert.equal(find("article").textContent, "Updated history");
  assert.equal(find(".fw-chat-subagent-card"), null);
  assert.equal(find(".fw-subthreads-count").textContent, "1");
  assert.equal(find(".fw-subthreads-running").hidden, true);
  find(".fw-subthreads-toggle").click();
  assert.match(find(".fw-subthreads-group-head").textContent, /Completed/);
});

for (const status of [404, 410]) {
  test("HTTP " + status + " clears the running card and the matching tray entry before commit", async t => {
    const { gap, lists, cards, fire, find, cursor } = await historyFixture(t);
    if (status === 410) find(".fw-subthreads-toggle").click();
    gap();
    fire(250);
    lists[0].resolve({ data: [] });
    await tick();
    cards[0].resolve(response(null, status));
    await tick();
    assert.equal(cursor(), "a-9");
    assert.equal(find(".fw-chat-subagent-card"), null);
    assert.equal(find(".fw-subthreads-row"), null);
    assert.equal(find(".fw-subthreads-count").textContent, "0");
    assert.equal(find(".fw-subthreads-running").hidden, true);
    assert.equal(find(".fw-subthreads-tray").hidden, true);
  });
}

test("a forced caller joining resync gets one chat repaint", async t => {
  const { win, lists, fire, gap } = await streamFixture(t);
  let paints = 0;
  win.renderChatPoll = () => paints++;
  gap();
  fire(250);
  await win.pollDelegateList(true);
  lists[0].resolve({ data: [worker("completed")] });
  await tick();
  assert.equal(paints, 1);
});

test("a delayed inspector cannot republish running after the console published completed, or vice versa", async t => {
  const { win, run, lists } = await streamFixture(t);
  const adhoc = Promise.withResolvers();
  const read = win.fwPanelRead;
  Object.assign(win, {
    DELEGATE_LIST_URL: "/v1/delegates?limit=100", orchSubStrip: null, orchFloatAgents: null, orchFloatQueue: null,
    orchThreadsLastActive: 0, orchThreadsLastCount: 0, adhocSnapshot: null,
    fwReadAdhoc: () => adhoc.promise,
    fwPanelRead: url => url.includes("delegates") ? read(url) : Promise.resolve({ data: { threads: [] } })
  });
  run(section("function classifySubStatus", "</script>") + section("let stripRequest =", "const orchOpenBtn ="));
  const slow = win.refreshOrchSubagentStrip();
  lists[0].resolve({ data: [worker("running")] });
  await tick();
  const fresh = win.pollDelegateList(false);
  lists[1].resolve({ data: [worker("completed")] });
  await fresh;
  win.adhocSnapshot = { data: { threads: [] } };
  adhoc.resolve(win.adhocSnapshot.data);
  await slow;
  assert.equal(win.__fwAllDelegates[0].state, "completed");
  assert.equal(win.__fwOrchSubagents.runningCount, 0);
  const stale = win.pollDelegateList(false);
  win.fwPanelReadsInvalidate("/v1/delegates");
  const newer = win.refreshOrchSubagentStrip();
  lists[3].resolve({ data: [worker("completed")] });
  await newer;
  lists[2].resolve({ data: [worker("running")] });
  await stale;
  assert.equal(win.allDelegates[0].state, "completed");
  assert.equal(win.__fwAllDelegates, win.allDelegates);
});

test("reopening the inspector waits for the saving cap and refreshes the new input and presets", async t => {
  const { win, reads, saves, preset, reopen } = colab(t);
  preset(200).click();
  const sheet = reopen();
  assert.equal(reads.length, 1);
  saves[0].resolve(response({ daily_cu_cap: 200 }));
  await tick();
  assert.equal(reads.length, 2);
  assert.equal(sheet.querySelector("input").value, "200");
  assert.equal(sheet.querySelector(".is-active").dataset.cuVal, "200");
  reads[1].resolve(response({ daily_cu_cap: 200 }));
  reads[0].resolve(response({ daily_cu_cap: 50 }));
  await tick();
  assert.equal(sheet.querySelector("input").value, "200");
  assert.equal(win.__fwColabRuntime.daily_cu_cap, 200);
});

for (const action of ["Start", "Stop", "ClearLock"]) {
  test("a delayed " + action + " failure and a failed status read preserve a confirmed cap", async t => {
    const { win, reads, saves, preset } = colab(t);
    const pending = win["__fwColab" + action + "Action"](action === "Start" ? "t4" : undefined);
    preset(200).click();
    saves[0].resolve(response({ daily_cu_cap: 200 }));
    await tick();
    assert.equal(win.__fwColabRuntime.daily_cu_cap, 200);
    reads[1].resolve(response({ error: "busy" }, 409));
    await tick();
    assert.equal(reads[2].url, "/v1/colab/status");
    reads[2].reject(new Error("offline"));
    await pending;
    assert.equal(win.__fwColabRuntime.daily_cu_cap, 200);
    assert.equal(win.__fwColabRuntime.busy, false);
    assert.match(win.__fwColabRuntime.status_error, /unavailable/);
  });
}

async function catalog(t) {
  const h = colab(t);
  const { win, run } = h;
  const file = "assets/model_catalog_panel.js";
  run(fs.readFileSync(path.resolve(__dirname, "../web", file), "utf8"), file);
  const root = win.document.createElement("section");
  win.document.body.append(root);
  win.FWModelPanel.mount(root, () => {});
  const button = label => [...root.querySelectorAll("button")].find(b => b.textContent === label);
  await button("Check notebook runtime").onclick();
  return { ...h, warm: button("24/7 off"), notice: root.querySelector('[role="status"]') };
}

test("the unmodified model catalog participates in the dashboard and inspector save lock in both directions", async t => {
  const { win, saves, reads, warm, notice, preset, always } = await catalog(t);
  preset(200).click();
  await warm.onclick();
  assert.equal(saves.length, 1);
  assert.match(notice.textContent, /in progress/);
  saves[0].resolve(response({ daily_cu_cap: 200 }));
  await tick();
  const saving = warm.onclick();
  assert.equal(saves.length, 2);
  assert.deepEqual(JSON.parse(saves[1].init.body), { always_active: true });
  preset(500).click();
  always.click();
  assert.equal(saves.length, 2);
  saves[1].resolve(Response.json({ always_active: true }));
  await tick();
  assert.equal(win.fwColabSettings.pending, null);
  reads[1].resolve(response({ always_active: true, daily_cu_cap: 200 }));
  await saving;
  assert.equal(warm.textContent, "24/7 on");
  assert.equal(win.__fwColabRuntime.daily_cu_cap, 200);
});

test("catalog confirmation reaches shared state before unlock even if its status refresh fails", async t => {
  const { win, saves, reads, warm, preset } = await catalog(t);
  const dashboard = win.document.createElement("div");
  win.renderOverviewProviders = () => { dashboard.innerHTML = win.__fwRenderColabControlsHtml(); };
  win.renderOverviewProviders();
  assert.equal(dashboard.querySelector("[data-colab-always-active]").checked, false);
  const saving = warm.onclick();
  const atUnlock = win.fwColabSettings.pending.then(() => win.__fwColabRuntime.always_active);
  saves[0].resolve(Response.json({ always_active: true }));
  assert.equal(await atUnlock, true);
  assert.equal(dashboard.querySelector("[data-colab-always-active]").checked, true);
  await tick();
  preset(200).click();
  saves[1].resolve(response({ daily_cu_cap: 200 }));
  await tick();
  reads[1].reject(new Error("offline"));
  await saving;
  assert.equal(warm.textContent, "24/7 on");
  assert.equal(win.__fwColabRuntime.always_active, true);
  assert.equal(win.__fwColabRuntime.daily_cu_cap, 200);
  const controls = win.document.createElement("div");
  controls.innerHTML = win.__fwRenderColabControlsHtml();
  assert.equal(controls.querySelector("[data-colab-always-active]").checked, true);
});

test("an unconfirmed catalog toggle cannot publish a new setting", async t => {
  const { win, saves, warm, notice } = await catalog(t);
  const saving = warm.onclick();
  saves[0].resolve(Response.json({ always_active: "true" }));
  await saving;
  assert.equal(win.__fwColabRuntime.always_active, false);
  assert.equal(warm.textContent, "24/7 off");
  assert.match(notice.textContent, /not confirmed/);
});

function captureDeadline(win) {
  win.__fwColabFetchTimeoutMs = 12345;
  let expire;
  const timer = win.setTimeout;
  win.setTimeout = (fn, ms) => {
    if (ms === 12345 && !expire) { expire = fn; return 12345; }
    return timer(fn, ms);
  };
  return () => expire();
}

for (const later of ["no change", "edit", "save"]) {
  test("cap timeout reconciles the active sheet after " + later + " without overwriting newer intent", async t => {
    const { win, reads, saves, input, preset } = colab(t);
    const expire = captureDeadline(win);
    preset(200).click();
    expire();
    await tick();
    assert.equal(input.disabled, false);
    if (later === "edit") {
      input.value = "300";
      input.dispatchEvent(new win.Event("input"));
    }
    if (later === "save") {
      preset(500).click();
      saves[1].resolve(response({ daily_cu_cap: 500 }));
      await tick();
    }
    reads[1].resolve(response({ daily_cu_cap: 100 }));
    await tick();
    assert.equal(input.value, later === "save" ? "500" : later === "edit" ? "300" : "100");
    assert.equal(win.__fwColabRuntime.daily_cu_cap, later === "save" ? 500 : 100);
    if (later !== "edit") assert.ok(preset(Number(input.value)).classList.contains("is-active"));
  });
}

for (const caller of ["cap", "always", "limit", "catalog"]) {
  for (const phase of ["fetch", "body"]) {
    test(caller + " stalled " + phase + " unlocks settings, forces a status read and ignores late completion", async t => {
      const { win, saves, reads, warm, preset, always, limit, save } = caller === "catalog" ? await catalog(t) : colab(t);
      reads[0].resolve(response({ daily_cu_cap: 50, always_active: false }));
      await tick();
      const expire = captureDeadline(win);
      if (caller === "cap") preset(200).click();
      if (caller === "always") always.click();
      if (caller === "limit") limit.dispatchEvent(new win.Event("change"));
      if (caller === "catalog") void warm.onclick();
      assert.equal(saves.length, 1);
      const body = Promise.withResolvers();
      if (phase === "body") {
        const stalled = { ok: true, status: 200, json: () => body.promise, clone() { return this; } };
        saves[0].resolve(stalled);
        await tick();
      }
      assert.ok(win.fwColabSettings.pending);
      expire();
      await tick();
      assert.ok(saves[0].init.signal.aborted);
      assert.equal(win.fwColabSettings.pending, null);
      assert.equal(save.disabled || limit.disabled || always.disabled, false);
      assert.equal(reads[1].url, "/v1/colab/status");
      reads[1].resolve(response({ daily_cu_cap: 50, always_active: false }));
      await tick();
      const late = { daily_cu_cap: 200, always_active: true };
      if (phase === "body") body.resolve(late);
      else saves[0].resolve(Response.json(late));
      await tick();
      assert.equal(win.__fwColabRuntime.daily_cu_cap, 50);
      assert.equal(win.__fwColabRuntime.always_active, false);
      preset(500).click();
      assert.equal(saves.length, 2);
      saves[1].resolve(response({ daily_cu_cap: 500 }));
      await tick();
      assert.equal(win.__fwColabRuntime.daily_cu_cap, 500);
    });
  }
}

test("a late subthread page cannot restore a removed worker or inflate truncated totals", async t => {
  const { win, find, gap, lists, cards, fire, cursor } = await historyFixture(t);
  const page = Promise.withResolvers();
  const opts = win.subthreadTrayOptions(false, { total: 4, running: 2, next: "older", older: () => page.promise });
  const tray = win.fwSubthreadsTray;
  tray.render(win.streamEl, "parent", [worker("running"), { ...worker("completed"), id: "keep" }], opts);
  find(".fw-subthreads-toggle").click();
  find(".fw-subthreads-more").click();
  gap();
  fire(250);
  lists[0].resolve({ data: [] });
  await tick();
  cards[0].resolve(response(null, 410));
  await tick();
  assert.equal(cursor(), "a-9");
  page.resolve({ agents: [worker("running"), { ...worker("running"), id: "other" }] });
  await tick();
  assert.equal(find('[data-subagent-id="worker"]'), null);
  assert.ok(find('[data-subagent-id="other"]'));
  assert.equal(find(".fw-subthreads-count").textContent, "3");
  assert.equal(find(".fw-subthreads-running").textContent, "1 running");
});
