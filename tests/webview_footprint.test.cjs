const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { readFileSync } = require("node:fs");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const html = require("./support/web_page.cjs").dashboardPage();

function section(start, end) {
  const i = html.indexOf(start), j = html.indexOf(end, i);
  assert.ok(i !== -1 && j > i, start);
  return html.slice(i, j);
}

function page(t, markup) {
  const { window } = new JSDOM(markup, { pretendToBeVisual: true });
  t.after(() => window.close());
  let id = 0;
  const frames = new Map();
  window.requestAnimationFrame = fn => { frames.set(++id, fn); return id; };
  window.cancelAnimationFrame = n => frames.delete(n);
  const flush = () => {
    const pending = [...frames.values()];
    frames.clear();
    for (const fn of pending) fn();
  };
  const document = window.document;
  return { window, document, frames, flush, $: key => document.getElementById(key) };
}

test("worker badge stays live while hidden and identical list polls preserve focus and fresh detail", t => {
  const ctx = page(t, '<div id="fwSidebarWorkersPane" hidden><div id="list"></div><div id="detail" hidden></div></div><span id="badge"></span>');
  const list = ctx.$("list"), detail = ctx.$("detail");
  const worker = { key: "adhoc:x", id: "x", threadId: "x", kind: "Ad-Hoc", title: "Job",
    snippet: "prefix", status: "running", detailText: "prefix with first ending" };
  Object.assign(ctx, {
    sbWorkersList: list, sbWorkerDetail: detail, sbWorkersBadge: ctx.$("badge"),
    activeWorkerFilter: "all", selectedWorkerKey: null, adhocLoadError: "", esc: String,
    classifySubStatus: () => ({ bucket: "in_progress", tone: "warn" }),
    loadThread: id => { ctx.opened = id; }
  });
  vm.runInNewContext(section("function isOpenWorker(item)", "async function fetchAdhocWorkers"), ctx);
  ctx.collectWorkersAndSubagents = () => [{ ...worker }];
  ctx.renderWorkersTab();
  assert.equal(ctx.$("badge").textContent, "1");
  assert.equal(list.childElementCount, 0);
  list.parentElement.hidden = false;
  ctx.renderWorkersTab();
  list.firstChild.click();
  const row = list.firstChild, button = ctx.$("fwSbWdOpenThreadBtn");
  row.focus();
  ctx.renderWorkersTab();
  assert.equal(ctx.document.activeElement, row);
  assert.equal(ctx.$("fwSbWdOpenThreadBtn"), button);
  worker.detailText = "prefix with changed ending";
  worker.threadId = "next";
  ctx.renderWorkersTab();
  assert.equal(list.firstChild, row);
  assert.match(detail.textContent, /changed ending/);
  ctx.$("fwSbWdOpenThreadBtn").click();
  assert.equal(ctx.opened, "next");
  worker.title = "New title";
  ctx.renderWorkersTab();
  assert.match(list.textContent, /New title/);
  list.firstChild.click();
  assert.ok(detail.hidden);
});

test("trace follows a pinned five-row burst once and respects scrolling away before paint", t => {
  const ctx = page(t, '<div id="stream"><div id="wrap"><div id="feed"></div></div></div>');
  const stream = ctx.$("stream"), traceFeed = ctx.$("feed");
  let top = 600, writes = 0, reads = 0;
  Object.defineProperties(stream, {
    clientHeight: { value: 400 },
    scrollHeight: { get() { reads++; return 1000 + 40 * traceFeed.childElementCount; } },
    scrollTop: { get: () => top, set(value) { writes++; top = value - 400; } }
  });
  Object.assign(ctx, { stream, traceFeed, wrap: ctx.$("wrap"), current: () => true, promptId: "p",
    phaseBadge: {}, latestWorkSnapshot: { tasks: [] },
    ORCH_PAGE: { bottomGap: 32 }, traceEvents: [], traceRowById: new Map(), fwRecentWork() {},
    thinkDetails: { dataset: {} }, tasksDetails: { dataset: {} },
    buildTraceRowElement: () => ctx.document.createElement("div") });
  vm.runInNewContext(section("let traceScrollPending", 'thinkDetails.addEventListener("toggle"'), ctx);
  function burst() {
    for (let i = 0; i < 5; i++) ctx.ingestTraceEvent({ kind: "tool_call" });
    assert.equal(ctx.frames.size, 1);
    ctx.flush();
  }
  burst();
  assert.equal(top, 800);
  assert.equal(reads, 2);
  ctx.ingestTraceEvent({ kind: "tool_call" });
  top = 500;
  ctx.flush();
  burst();
  assert.equal(top, 500);
  assert.equal(writes, 1);
});

test("the trace consumes every delta but paints once, preserves open rows and suspends hidden Orbit", t => {
  const ctx = page(t, '<html data-mode="engineer"><body><div id="bubble"></div></body></html>');
  const orbit = { updates: 0, setView() {}, setSuspended(v) { this.paused = v; },
    updateTrace(snap) { this.updates++; this.snap = snap; }, destroy() { this.closed = true; } };
  ctx.window.FwOrbisTraceOrbit = { mount(host, opts) {
    assert.equal(opts.pollAdhoc, false);
    assert.equal(opts.syncHostGlobals, false);
    return orbit;
  } };
  vm.runInNewContext(section('const ICON_PATHS = Object.freeze({', "/* ── Standalone Delegate Finished")
    .replace(/^/, 'const SVG_NS = "http://www.w3.org/2000/svg";\n'), ctx);
  const store = ctx.window.PromptTraceStore;
  store.startPrompt({ promptId: "test" });
  const bubble = ctx.$("bubble");
  const stage = ctx.mountStageInBubble(bubble);
  store.ingestEvent({ id: "file", kind: "tool_call", title: "Read file", status: "running" });
  for (const detail of ["one", "two", "three"]) store.ingestEvent({ kind: "delta", detail });
  assert.equal(ctx.frames.size, 1);
  assert.equal(store.getSnapshot().events.at(-1).detail, "onetwothree");
  ctx.flush();
  const first = bubble.querySelector("details");
  first.open = true;
  first.querySelector("summary").focus();
  store.ingestEvent({ kind: "delta", detail: "four" });
  ctx.flush();
  assert.equal(bubble.querySelector("details"), first);
  assert.equal(ctx.document.activeElement, first.querySelector("summary"));
  assert.equal(bubble.querySelector(".fw-p3-live-text").textContent, "onetwothreefour");
  store.ingestEvent({ id: "file", kind: "tool_result", detail: "finished" });
  ctx.flush();
  assert.equal(bubble.querySelector("details").open, true);
  assert.match(bubble.querySelector("details").textContent, /finished/);
  stage.setStageView("orbit", true);
  assert.equal(orbit.updates, 1);
  bubble.querySelector(".fw-p3-collapse-btn").click();
  assert.equal(orbit.paused, true);
  store.syncAdhoc([{ id: "job" }]);
  ctx.flush();
  assert.equal(orbit.updates, 1);
  bubble.querySelector(".fw-p3-collapse-btn").click();
  assert.equal(orbit.paused, false);
  assert.equal(orbit.snap.adhoc[0].id, "job");
  stage.setStageView("timeline", true);
  assert.equal(orbit.paused, true);
  store.syncAdhoc([]);
  stage.destroy();
  assert.equal(ctx.frames.size, 0);
  assert.ok(orbit.closed);
});

test("the stage shows the timeline when the 3D orbit script does not load, and can retry", async t => {
  const ctx = page(t, '<html data-mode="engineer"><body><div id="bubble"></div></body></html>');
  vm.runInNewContext('const SVG_NS = "http://www.w3.org/2000/svg";\n' +
    section("const ICON_PATHS = Object.freeze({", "/* ── Standalone Delegate Finished"), ctx);
  const loads = [];
  ctx.window.fwLoadScript = id => new Promise((resolve, reject) => loads.push({ id, resolve, reject }));
  const stage = ctx.mountStageInBubble(ctx.$("bubble"));
  const hidden = name => ctx.document.querySelector(name).hidden;
  const settle = async run => { run(); await new Promise(setImmediate); };
  for (const fail of [load => load.reject(Error("offline")), load => load.resolve()]) {
    stage.setStageView("orbit", true);
    assert.equal(hidden(".fw-p3-orbit-host"), false);
    assert.equal(loads.at(-1).id, "fwOrbisTraceOrbitScript");
    await settle(() => fail(loads.at(-1)));
    assert.equal(hidden(".fw-p3-orbit-host"), true);
    assert.equal(hidden(".fw-p3-timeline-host"), false);
  }
  stage.setStageView("orbit", true);
  let mounted = 0;
  ctx.window.FwOrbisTraceOrbit = { mount() {
    mounted++;
    return { setView() {}, setSuspended() {}, updateTrace() {}, destroy() {} };
  } };
  await settle(() => loads.at(-1).resolve());
  assert.equal(mounted, 1);
  assert.equal(hidden(".fw-p3-orbit-host"), false);
  stage.destroy();
});

test("without an observer the stage shows existing live text on mount", t => {
  const ctx = page(t, '<div id="bubble"></div>');
  vm.runInNewContext('const SVG_NS = "http://www.w3.org/2000/svg";\n' +
    section("const ICON_PATHS = Object.freeze({", "/* ── Standalone Delegate Finished"), ctx);
  const store = ctx.window.PromptTraceStore;
  store.startPrompt({ promptId: "early" });
  store.ingestEvent({ kind: "delta", detail: "already here" });
  const stage = ctx.mountStageInBubble(ctx.$("bubble"));
  assert.equal(ctx.document.querySelector(".fw-p3-live-text").textContent, "already here");
  stage.destroy();
});

test("returning to a stage refreshes Ad-Hoc immediately and ignores older reads", async t => {
  const ctx = page(t, '<html data-mode="engineer"><body><div id="bubble"></div></body></html>');
  const requests = [];
  let visible;
  ctx.window.IntersectionObserver = class {
    constructor(fn) { visible = v => fn([{ isIntersecting: v }]); }
    observe() {}
    disconnect() {}
  };
  ctx.fwTimedRequest = (_, run) => run();
  ctx.fetch = () => new Promise(resolve => requests.push(status =>
    resolve({ ok: true, json: () => ({ threads: [{ id: "a", status }] }) })));
  vm.runInNewContext('const SVG_NS = "http://www.w3.org/2000/svg";\n' +
    section("const ICON_PATHS = Object.freeze({", "/* ── Standalone Delegate Finished") +
    section("let adhocSnapshot;", "function fwAfterPaint") +
    section("async function syncStageAdhoc()", "/* Seed initial host snapshots") +
    'activeStageCtl = mountStageInBubble(document.getElementById("bubble"));', ctx);
  visible(true);
  visible(false);
  visible(true);
  assert.equal(requests.length, 2);
  requests[1]("done");
  await new Promise(setImmediate);
  requests[0]("running");
  await new Promise(setImmediate);
  assert.equal(ctx.window.PromptTraceStore.getSnapshot().adhoc[0].status, "done");
  const collapse = ctx.document.querySelector(".fw-p3-collapse-btn");
  ctx.syncStageAdhoc();
  collapse.click();
  collapse.click();
  assert.equal(requests.length, 4);
  requests[2]("running");
  await new Promise(setImmediate);
  await ctx.syncStageAdhoc();
  assert.equal(requests.length, 4, "stale completion cannot unlock the current read");
  requests[3]("finished");
  await new Promise(setImmediate);
  assert.equal(ctx.window.PromptTraceStore.getSnapshot().adhoc[0].status, "finished");
});

test("only observed running-to-complete transitions emit milestones across partial reads", t => {
  const ctx = page(t, '<div id="orchStream"></div>');
  Object.assign(ctx, { delegateTitle: s => s.id, buildCollapsibleRow: () => ctx.document.createElement("details") });
  vm.runInNewContext(section("const runningDelegates =", "/* ── Offline Pending-Send"), ctx);
  const update = (...states) => ctx.processDelegateTransitions({ subs: states.map((status, id) => ({ id: "id-" + id, status })) });
  update("running", "done", "working");
  update();
  update("done", "done", "failed");
  update("done", "done", "done");
  assert.equal(ctx.$("orchStream").childElementCount, 1);
  assert.equal(vm.runInNewContext("runningDelegates.size", ctx), 0);
});

test("missing terminal churn is bounded while repeated and partially omitted delegates stay tracked", t => {
  const ctx = page(t, '<div id="orchStream"></div>');
  Object.assign(ctx, { delegateTitle: s => s.id, buildCollapsibleRow: () => ctx.document.createElement("details") });
  vm.runInNewContext(section("const runningDelegates =", "/* ── Offline Pending-Send"), ctx);
  let now = 0;
  ctx.Date = { now: () => now };
  const tracked = vm.runInNewContext("runningDelegates", ctx);
  const active = { id: "long", status: "running" };
  for (let i = 0; i < 100; i++) {
    const subs = Array.from({ length: 100 }, (_, j) => ({ id: i + "-" + j, status: "running" }));
    if (i % 2 === 0) subs.push(active);
    ctx.processDelegateTransitions({ loaded: i % 2 === 0, subs });
  }
  assert.ok(tracked.size <= 2048);
  assert.ok(!tracked.has("0-0"));
  assert.ok(tracked.has("99-99"));
  now += 31 * 60 * 1000;
  ctx.processDelegateTransitions({ loaded: false, subs: [] });
  assert.ok(tracked.has("long"), "a failed read cannot age out the active run");
  ctx.processDelegateTransitions({ loaded: true, subs: [{ ...active, status: "done" }] });
  assert.equal(ctx.$("orchStream").childElementCount, 1);
  assert.equal(tracked.size, 0, "expired missing rows leave on the next successful read");
});

test("older lane responses cannot replace a newer completion or render after hide", async t => {
  const ctx = page(t, '<div id="overviewParallelLanesPanel"><div id="parallelLanesList"></div>' +
    '<button id="parallelLanesRefreshBtn"></button></div>');
  const pending = [];
  let visible;
  Object.assign(ctx, {
    routes: { V1_ROUTES: { getDelegates: "/v1/delegates" } },
    IntersectionObserver: class { constructor(fn) { visible = v => fn([{ isIntersecting: v }]); } observe() {} },
    fwVisibleInterval: fn => fn, fwStopInterval() {},
    fetch(url) {
      if (url !== "/v1/delegates?limit=200") return { ok: true, json: () => ({}) };
      return new Promise(resolve => pending.push(state =>
        resolve({ ok: true, json: () => ({ delegates: [{ id: "test", state }] }) })));
    }
  });
  const script = html.match(/<script id="fwParallelLanesScript">([\s\S]*?)<\/script>/)[1];
  await vm.runInNewContext(script.replace(/import\("[^"]+"\)/, "Promise.resolve(routes)"), ctx);
  visible(true);
  visible(false);
  assert.equal(ctx.$("parallelLanesRefreshBtn").disabled, false);
  pending[0]("running");
  await new Promise(setImmediate);
  const list = ctx.$("parallelLanesList");
  assert.equal(list.childElementCount, 0);
  visible(true);
  const latest = ctx.window.refreshParallelWorkLanes();
  pending[2]("done");
  await latest;
  pending[1]("running");
  await new Promise(setImmediate);
  assert.match(list.textContent, /done/i);
  assert.equal(list.querySelector("button"), null);
});

test("lanes arm once near the viewport, pause offscreen and still support explicit refresh", async t => {
  const ctx = page(t, '<div id="overviewParallelLanesPanel"><div id="parallelLanesList"></div></div>');
  const timers = new Set();
  let observe, calls = 0;
  Object.assign(ctx, {
    routes: { V1_ROUTES: { getDelegates: "/v1/delegates" } },
    IntersectionObserver: class { constructor(fn) { observe = visible => fn([{ isIntersecting: visible }]); }
      observe(panel) { assert.equal(panel, ctx.$("overviewParallelLanesPanel")); } },
    fwVisibleInterval(fn) { timers.add(fn); return fn; }, fwStopInterval(fn) { timers.delete(fn); },
    async fetch() { calls++; return { ok: true, json: async () => ({ delegates: [] }) }; }
  });
  const script = html.match(/<script id="fwParallelLanesScript">([\s\S]*?)<\/script>/)[1];
  await vm.runInNewContext(script.replace(/import\("[^"]+"\)/, "Promise.resolve(routes)"), ctx);
  observe(false);
  assert.equal(calls, 0);
  observe(true);
  observe(true);
  assert.equal(calls, 3);
  assert.equal(timers.size, 1);
  observe(false);
  assert.equal(timers.size, 0);
  await ctx.window.refreshParallelWorkLanes();
  assert.equal(calls, 6);
  observe(true);
  assert.equal(calls, 9);
});

test("offscreen stages stop rendering, consume the latest state on return and disconnect on teardown", t => {
  const ctx = page(t, '<html data-mode="engineer"><body><div id="bubble"></div></body></html>');
  let setVisible, disconnected = false;
  ctx.window.IntersectionObserver = class {
    constructor(fn) { setVisible = v => fn([{ isIntersecting: v }]); }
    observe() {}
    disconnect() { disconnected = true; }
  };
  vm.runInNewContext('const SVG_NS = "http://www.w3.org/2000/svg";\n' +
    section("const ICON_PATHS = Object.freeze({", "/* ── Standalone Delegate Finished"), ctx);
  const store = ctx.window.PromptTraceStore;
  store.startPrompt({ promptId: "a" });
  const bubble = ctx.$("bubble");
  const stage = ctx.mountStageInBubble(bubble);
  store.syncLive({ gate_queue: { queued: 1 }, prompt_trace: { rag: { hits: 4 } } });
  assert.equal(store.getSnapshot().gate_queue.queued, 1);
  assert.equal(store.getSnapshot().rag.hits, 4);
  assert.equal(ctx.frames.size, 0);
  assert.equal(stage.needsAdhoc(), false);
  setVisible(true);
  assert.equal(stage.needsAdhoc(), true);
  assert.match(bubble.textContent, /4 hits/);
  store.ingestEvent({ kind: "delta", detail: "first" });
  setVisible(false);
  store.ingestEvent({ kind: "delta", detail: "second" });
  assert.equal(ctx.frames.size, 0);
  setVisible(true);
  assert.equal(bubble.querySelector(".fw-p3-live-text").textContent, "firstsecond");
  stage.destroy();
  assert.ok(disconnected);
});

test("paint containment skips pipeline chips and estimates compact history rows", () => {
  const css = readFileSync(require.resolve("../web/assets/styles/theme-surface-parity-20261211-b.css"), "utf8");
  assert.doesNotMatch(css, /\.orch-pipeline-stage[^{]*\{[^}]*content-visibility:\s*auto/);
  assert.match(css, /\.dfh-item\s*\{\s*--estimated-row-height:\s*2\.75rem;/);
  assert.match(css, /\.dfh-item\)[^{]*\{[^}]*contain-intrinsic-block-size:\s*auto var\(--estimated-row-height/);
});

test("pipeline refreshes share a frame and unchanged stages keep their DOM", t => {
  const ctx = page(t, '<button id="orchPipelineTogglePill"></button><div id="orchPipelineCard" hidden><div id="orchPipelineStages"></div></div>');
  vm.runInNewContext(readFileSync(require.resolve("../web/assets/orch_thinking_pipeline.js"), "utf8"), ctx);
  const stages = ctx.$("orchPipelineStages");
  assert.equal(stages.childElementCount, 0);
  ctx.$("orchPipelineTogglePill").click();
  const first = stages.firstElementChild;
  assert.ok(first);
  for (let i = 0; i < 12; i++) ctx.window.__fwRefreshOrchPipeline();
  assert.equal(ctx.frames.size, 1);
  ctx.flush();
  assert.equal(stages.firstElementChild, first);
  ctx.window.__fwOrchPromptActive = true;
  ctx.window.__fwRefreshOrchPipeline();
  ctx.flush();
  assert.match(stages.textContent, /Prompting/);
});

test("closed customization panels defer rendering and visible settings pick up live provider changes", t => {
  const ctx = page(t, '<div id="settingsBackdrop"></div><div id="customizeFwBackdrop"></div>' +
    '<div id="settingsOverviewBlocksList"></div><div id="settingsOverviewProvidersList"></div>' +
    '<div id="customizeBlocksList"></div><div id="customizeProvidersList"></div>');
  const provider = { id: "p", name: "Test", short: "p", win5h: 2, remainingText: "today" };
  Object.assign(ctx, { state: { providers: [provider], overviewBlocks: {} }, OVERVIEW_BLOCK_DEFS: [],
    isGuideDismissed: () => false, escapeHtml: String });
  vm.runInNewContext(section("function renderOverviewBlocksIntoHost(", "function openCustomizeFw("), ctx);
  const settings = ctx.$("settingsOverviewProvidersList");
  ctx.renderCustomizeModal();
  assert.equal(settings.childElementCount, 0);
  ctx.$("settingsBackdrop").classList.add("is-open");
  ctx.renderCustomizeModal();
  const first = settings.firstChild;
  assert.match(first.textContent, /2%/);
  ctx.renderCustomizeModal();
  assert.equal(settings.firstChild, first);
  provider.win5h = 8;
  ctx.renderCustomizeModal();
  assert.match(settings.textContent, /8%/);
  assert.equal(ctx.$("customizeProvidersList").childElementCount, 0);
  ctx.renderCustomizeModal(true);
  assert.match(ctx.$("customizeProvidersList").textContent, /8%/);
});

test("recent T3 rows keep their node and click through to the latest metadata", t => {
  const ctx = page(t, '<div id="threads"></div>');
  const first = { id: "a", title: "one", version: 1 };
  Object.assign(ctx, { activeFilter: "all", t3Page: [first], searchInput: { value: "" },
    listEl: ctx.$("threads"), esc: String, isScheduledThreadRecord: () => false,
    loadThread: (_, __, record) => { ctx.opened = record; } });
  vm.runInNewContext(section("function t3Button(", "function t3Render()"), ctx);
  ctx.t3Recent();
  const row = ctx.listEl.firstChild;
  ctx.t3Page = [{ ...first, version: 2 }];
  ctx.t3Recent();
  assert.equal(ctx.listEl.firstChild, row);
  row.click();
  assert.equal(ctx.opened.version, 2);
  ctx.t3Page[0].title = "changed";
  ctx.t3Recent();
  assert.match(ctx.listEl.textContent, /changed/);
  ctx.searchInput.value = "x";
  ctx.t3Recent();
  assert.equal(ctx.listEl.childElementCount, 0);
});

test("running T3 rows replace the empty running note", t => {
  const ctx = page(t, '<div id="threads"><div class="live-empty-note">No active runs right now.</div></div>');
  Object.assign(ctx, { activeFilter: "running", searchInput: { value: "" }, listEl: ctx.$("threads"),
    t3RunningThreads: () => [{ id: "a", title: "Task A" }], esc: String, isScheduledThreadRecord: () => false });
  vm.runInNewContext(section("function t3Button(", "function t3Render()"), ctx);
  ctx.t3Recent();
  assert.match(ctx.listEl.textContent, /Task A/);
  assert.equal(ctx.listEl.querySelector(".live-empty-note"), null);
});

test("pinned threads render above recent T3 threads in All and Running views and stay ordered on re-poll", t => {
  const ctx = page(t, '<div id="threads"></div>');
  const allThreads = [
    { id: "normal-1", title: "Regular Chat", status: "completed", updated_at: new Date().toISOString() },
    { id: "pinned-1", title: "Pinned Chat", status: "completed", pinned: true, updated_at: "2026-12-17T07:00:00Z" },
    { id: "orch-1", title: "Project Feed", role: "project_feed", status: "idle", updated_at: "2026-12-17T06:00:00Z" },
  ];
  Object.assign(ctx, {
    activeFilter: "all",
    activeThreadId: "",
    allThreads,
    archivedThreads: [],
    allSchedules: [],
    allDelegates: [],
    t3Page: [{ id: "t3-1", title: "T3 Alpha", status: "running" }, { id: "t3-2", title: "T3 Beta", status: "idle" }],
    t3RunningThreads: () => [{ id: "t3-run", title: "T3 Running", status: "running" }],
    searchInput: { value: "" },
    listEl: ctx.$("threads"),
    pendingThreadPress: null,
    renderedThreads: new Map(),
    collectRunningIdSet: () => new Set(),
    collectSubagentEntries: () => [],
    collectRunningItems: () => allThreads.filter(item => item.pinned).map(item => ({ ...item, status: "running" })),
    classifySubStatus: () => ({ bucket: "idle" }),
    isRunningStatus: st => st === "running",
    isFailedStatus: () => false,
    isMainConsoleThread: () => false,
    isScheduledThreadRecord: () => false,
    normStatus: item => item.status || "completed",
    formatThreadSource: () => "orbis",
    bareSubagentId: vm.runInNewContext(section("function bareSubagentId(", "function mergeSubagents(") + "bareSubagentId"),
    loadThread: (_, __, record) => { ctx.opened = record; },
    THREAD_LIST_LIMIT: 50, MAIN_CONSOLE_ID: "main-console",
    esc: String,
  });
  vm.runInNewContext(
    section("function t3Button(", "function t3Render()") +
    section("let lastThreadMarkup =", "function openScheduleAsThread"),
    ctx,
  );

  ctx.renderThreadList(allThreads, false);
  const titles = () => Array.from(ctx.listEl.children, el => el.querySelector(".fw-chats-thread-title")?.textContent);
  assert.deepEqual(titles(), ["Subs", "Project Feed", "Pinned Chat", "T3 Alpha", "T3 Beta", "Regular Chat"]);

  // Identical re-poll preserves existing T3 nodes below Pinned.
  const t3Node = ctx.listEl.querySelector("[data-t3-recent]");
  ctx.renderThreadList(allThreads, false);
  assert.equal(ctx.listEl.querySelector("[data-t3-recent]"), t3Node);
  assert.deepEqual(titles(), ["Subs", "Project Feed", "Pinned Chat", "T3 Alpha", "T3 Beta", "Regular Chat"]);

  // Displaced T3 row above Pinned is repositioned below Pinned without losing node identity.
  ctx.listEl.prepend(t3Node);
  ctx.t3Recent();
  assert.equal(ctx.listEl.querySelector("[data-t3-recent]"), t3Node);
  assert.deepEqual(titles(), ["Subs", "Project Feed", "Pinned Chat", "T3 Alpha", "T3 Beta", "Regular Chat"]);

  // Only unpinned inactive rows age out. A dated fixture must not turn the
  // ordering assertion above into a test of today's wall clock.
  allThreads[0].updated_at = new Date(0).toISOString();
  ctx.renderThreadList(allThreads, false);
  assert.deepEqual(titles().filter(Boolean), ["Subs", "Project Feed", "Pinned Chat", "T3 Alpha", "T3 Beta"]);
  assert.match(ctx.$("fwToggleOlderThreadsBtn").textContent, /Show 1 older ephemeral/);

  // The bridge snapshot also feeds project detail and archives. Only pinned
  // and appointed T3 rows belong in the native list ahead of recent cards.
  ctx.window.FW_PROJECTS_API = { forThread: id => id === "t3:lead" ? { name: "Project" } : null };
  ctx.t3Page = [
    { id: "lead", title: "Linked", pinned: true },
    { id: "archived", title: "Archived", archived: true },
    { id: "pin", title: "T3 Pin", pinned: true },
    ...ctx.t3Page, { id: "third", title: "Third" }, { id: "older", title: "Older" }
  ];
  ctx.window.__fwT3Threads = ctx.t3Page.map(t => ({ ...t, id: "t3:" + t.id }));
  const linked = { thread_id: "t3:lead", title: "Local copy" };
  ctx.renderThreadList([...allThreads, linked], false);
  assert.deepEqual(titles().filter(Boolean), ["Linked", "Subs", "Project Feed", "Pinned Chat", "T3 Pin", "T3 Alpha", "T3 Beta", "Third"]);
  const cards = () => Array.from(ctx.listEl.querySelectorAll("[data-t3-recent]"), n => n.dataset.chatTid);
  assert.deepEqual(cards(), ["t3:t3-1", "t3:t3-2", "t3:third"]);
  ctx.renderThreadList(allThreads, false);
  assert.equal(ctx.listEl.querySelectorAll('[data-chat-tid="t3:lead"]').length, 1);
  assert.deepEqual(cards(), ["t3:t3-1", "t3:t3-2", "t3:third"]);

  // Running filter also keeps Pinned rows above running T3 rows.
  ctx.activeFilter = "running";
  ctx.renderThreadList(allThreads, false);
  assert.deepEqual(titles(), ["Subs", "Pinned Chat", "T3 Running"]);
});
