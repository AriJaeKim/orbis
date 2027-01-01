import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";
import { dashboardPage } from "./support/web_page.cjs";

const html = dashboardPage();
function between(start, end) {
  const a = html.indexOf(start);
  const b = html.indexOf(end, a);
  assert.ok(a >= 0 && b > a, start);
  return html.slice(a, b);
}
const network = between('<script id="fwNetwork">', "</script>").split("\n").slice(1).join("\n");
const tick = () => new Promise(resolve => setImmediate(resolve));
const response = (status, data) => ({ status, ok: status === 200, json: async () => data });
const hang = () => new Promise(() => {});

function setup(t, fetch) {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const window = new EventTarget();
  const document = new EventTarget();
  Object.assign(window, { fetch, document, location: { origin: "https://example.test" },
    setTimeout, clearTimeout, URL, AbortController, DOMException, CustomEvent, window });
  const ctx = vm.createContext(window);
  vm.runInContext(network, ctx);
  return ctx;
}

test("login overlay suppresses cookie refresh until sign-in clears it", async t => {
  const calls = [];
  const ctx = setup(t, async url => {
    calls.push(url);
    return response(url === "/" ? 200 : 401);
  });
  ctx.document.getElementById = id => id === "fwAuthLoginOverlay" ? {} : null;
  await assert.rejects(ctx.fwPanelRead("/v1/live"), /HTTP 401/);
  assert.deepEqual(calls, []);
  const check = t.mock.fn();
  ctx.__fwCheckAuthGate = check;
  for (const url of ["/v1/live", "/v1/loops/catalog"]) assert.equal((await ctx.fetch(url)).status, 401);
  assert.deepEqual(calls, ["/v1/live", "/v1/loops/catalog"]);
  assert.equal(check.mock.callCount(), 0);
  ctx.document.getElementById = () => null;
  await ctx.fetch("/v1/live");
  assert.deepEqual(calls.slice(-3), ["/v1/live", "/", "/v1/live"]);
  assert.equal(check.mock.callCount(), 1);
});

test("panel readers share one bounded retry sequence, then release failed reads", async t => {
  let calls = 0;
  const ctx = setup(t, async () => response(++calls <= 3 ? 503 : 200, "ok"));
  vm.runInContext("Math.random = () => 0.9999", ctx);
  const pending = ctx.fwPanelRead("/v1/live");
  assert.equal(ctx.fwPanelRead("/v1/live"), pending);
  const failure = assert.rejects(pending, /HTTP 503/);
  for (const delay of [999, 1749]) {
    await tick();
    const before = calls;
    t.mock.timers.tick(delay - 1);
    assert.equal(calls, before);
    t.mock.timers.tick(1);
    await tick();
    assert.equal(calls, before + 1);
  }
  await failure;
  assert.equal((await ctx.fwPanelRead("/v1/live")).data, "ok");
  assert.equal(calls, 4);
});

test("catalog GET retries 503 and transport errors but returns other HTTP errors directly", async t => {
  const statuses = [503, 0, 200, 403];
  const ctx = setup(t, async () => {
    const status = statuses.shift();
    if (!status) throw Error("offline");
    return { ...response(status), text: async () => "[]" };
  });
  vm.runInContext(between("  const WAVE_API_TIMEOUT_MS", "  function setStatus(el, msg, tone)") +
    "this.catalog = () => apiJsonLive('/v1/loops/catalog');", ctx);
  vm.runInContext("Math.random = () => 0", ctx);
  const result = ctx.catalog();
  await tick();
  t.mock.timers.tick(750);
  await tick();
  t.mock.timers.tick(1500);
  assert.equal((await result).status, 200);
  assert.equal((await ctx.catalog()).status, 403);
  assert.deepEqual(statuses, []);
});

test("Mika includes the exact 24-hour boundary and unknown dates without mutating the PR feed", () => {
  const now = Date.parse("2026-12-14T12:00:00Z");
  const items = [{ updatedAt: "2026-12-13T11:59:59Z" }, { updated_at: "2026-12-13T12:00:00Z" },
    { updatedAt: "2026-12-14T11:00:00Z" }, {}, { updatedAt: "invalid" }];
  const ctx = vm.createContext({ Date: { now: () => now, parse: Date.parse },
    liveData: { open_prs: { items } }, computeCompanionMood: () => ({}) });
  vm.runInContext(between("  const STALE_PR_WINDOW_MS", "  function handleCompanionChat"), ctx);
  assert.match(ctx.buildCompanionLocalReply("PR count"), /4 recent \(24h\)/);
  assert.deepEqual([...ctx.openPrView(items).recent], items.slice(1));
  assert.equal(items.length, 5);
});

test("overview and hub label the 24h count and retain every old conflict ahead of capped rows", () => {
  const old = "2020-01-01T00:00:00Z";
  const items = [{ number: 1, updatedAt: new Date().toISOString() }, { number: 2, updatedAt: old },
    ...Array.from({ length: 7 }, (_, i) => ({ number: i + 3, updatedAt: old, mergeable: "conflicting", isDraft: true }))];
  const data = { open_prs: { ok: true, items } };
  const rows = [];
  const elements = { ragStage1Stat: {}, ragStage2Stat: {}, openPrsLed: {}, dfhPendingCountTag: {},
    ragChunksList: { appendChild: row => rows.push(row.innerHTML) }, dfhReviewsList: {} };
  const ctx = vm.createContext({ window: {}, $: id => elements[id], document: { createElement: () => ({}) },
    escapeHtml: String, safeHttpUrl: () => "#" });
  vm.runInContext(between("  const STALE_PR_WINDOW_MS", "  function buildCompanionLocalReply") +
    between("  function fwNormalizeWorktrees(", "  function saveInbox(") +
    between("  function renderLiveOverviewStream", "  function applySwimlaneZoom") +
    between("  const DEFAULT_VISIBLE_DEVICES", "  function syncPlainEnglishLabels"), ctx);
  ctx.renderLiveOverviewStream(data);
  ctx.renderDefaultFleetHubLive(data);
  assert.equal(elements.ragStage1Stat.textContent, "1 recent (24h)");
  assert.equal(elements.ragStage2Stat.textContent, "7 conflicts");
  assert.equal(elements.openPrsLed.className, "led danger");
  assert.equal(elements.dfhPendingCountTag.textContent, "1 recent (24h) · 7 conflicts");
  assert.equal(rows.length, 7);
  assert.match(rows.at(-1), /#9 .*CONFLICTING/);
  assert.match(elements.dfhReviewsList.innerHTML, /#9 .*Needs rebase/);
  assert.doesNotMatch(elements.dfhReviewsList.innerHTML, /#2 /);
});

test("forced live refresh bypasses an older shared read and ignores late poll completion", async t => {
  const reads = [], rendered = [];
  const ctx = setup(t, url => new Promise(resolve => reads.push({ url, resolve })));
  Object.assign(ctx, { liveInFlight: false, liveUsingCachedSnapshot: false, $: () => null, isPollResponseStale: () => false,
    saveLiveSnapshotCache() {}, hydrateFromLive: data => rendered.push(data), showToast() {}, fmtClockShort() {} });
  vm.runInContext(between("  async function fetchLive(force)", "  function buildAuxFetchInit"), ctx);
  const poll = ctx.fetchLive(false);
  const shared = ctx.fwPanelRead("/v1/live?refresh=1");
  const forced = ctx.fetchLive(true);
  assert.deepEqual(reads.map(r => r.url), ["/v1/live", "/v1/live?refresh=1", "/v1/live?refresh=1"]);
  reads[2].resolve(response(200, "new"));
  await forced;
  reads[0].resolve(response(200, "old"));
  reads[1].resolve(response(200, "shared"));
  await Promise.all([poll, shared]);
  assert.deepEqual(rendered, ["new"]);
});

test("a rejected login or reset is submitted once without cookie refresh", async t => {
  const calls = [];
  const ctx = setup(t, async input => {
    calls.push(input);
    return response(input === "/" ? 200 : 401);
  });
  const inputs = ["/v1/auth/login", "https://example.test/v1/auth/reset",
    new Request("https://example.test/v1/auth/login", { method: "POST" }),
    new URL("https://example.test/v1/auth/login"), "/v1/other/../auth/reset"];
  for (const input of inputs) {
    const result = await ctx.fetch(input, { method: "POST", body: "{}" });
    assert.equal(result.status, 401);
  }
  assert.deepEqual(calls, inputs);
});

test("a hung HEAD releases the shared refresh at the deadline and the next 401 recovers", async t => {
  const heads = [];
  let requests = 0;
  const ctx = setup(t, async (url, init) => {
    if (url !== "/") return response(++requests <= 2 ? 401 : 200);
    heads.push(init);
    return heads.length === 1 ? hang() : response(200);
  });
  const pending = ctx.fetch("/v1/threads");
  await tick();
  assert.equal(heads[0].method, "HEAD");
  const timeout = Number(network.match(/AUTH_REFRESH_TIMEOUT_MS = (\d+)/)[1]);
  t.mock.timers.tick(timeout - 1);
  assert.equal(heads[0].signal.aborted, false);
  t.mock.timers.tick(1);
  assert.equal((await pending).status, 401);
  assert.equal(heads[0].signal.aborted, true);
  assert.equal((await ctx.fetch("/v1/threads")).status, 200);
  assert.equal(heads.length, 2);
  assert.equal(requests, 3);
});

test("aborting one waiter leaves a single refresh and one retry for the other", async t => {
  let release;
  const calls = [];
  const ctx = setup(t, async url => {
    calls.push(url);
    if (url === "/") return new Promise(resolve => { release = resolve; });
    return response(calls.length > 3 ? 200 : 401);
  });
  const controller = new AbortController();
  const cancelled = ctx.fetch("/v1/status", { signal: controller.signal });
  const other = ctx.fetch("/v1/threads");
  await tick();
  controller.abort();
  await assert.rejects(cancelled, { name: "AbortError" });
  release(response(200));
  assert.equal((await other).status, 200);
  assert.deepEqual(calls, ["/v1/status", "/v1/threads", "/", "/v1/threads"]);
});

function chats(t, fetch) {
  const ctx = setup(t, fetch);
  const retry = new EventTarget();
  const banner = { hidden: true, querySelector: () => retry };
  ctx.document.getElementById = id => id === "chatsThreadError" ? banner : null;
  Object.assign(ctx, {
    mainConsoleBtn: new EventTarget(), mainConsoleStar: {},
    banner, retry, searchInput: null, pendingThreadPress: null, renderedThreads: new Map(),
    listEl: { innerHTML: "Loading threads…", querySelectorAll: () => [], querySelector: () => null },
    collectRunningIdSet: () => new Set(), collectSubagentEntries: () => [], normStatus: () => "idle",
    isRunningStatus: () => false, isFailedStatus: () => false, formatThreadSource: () => "Native",
    esc: String, t3Recent() {}, updateFloatingPill() {}, renderSideChatsBar() {}, loadThread() {},
    fetchSchedulesForChats() {}, demo: false, isOrchVisible: () => false, setStatus(text) { ctx.status = text; }
  });
  vm.runInContext([
    between("let allThreads = [];", "const LONG_PRESS_MS"),
    between("const THREAD_LIST_PAGE =", "const threadActionDialog"),
    "let archivedThreads = [];",
    between("const pendingAdhocIds = new Set();", "function saveMainConsoleSnapshot()"),
    between("function isScheduledThreadRecord(", "const SCHEDULED_SORT_STORAGE_KEY"),
    between("let lastThreadMarkup =", "function openScheduleAsThread"),
    between("const THREAD_FETCH_TIMEOUT_MS =", "function updateFloatingPill()"),
    between("const CHAT_STATUS_TIMEOUT_MS =", "function copySelectOptions"),
  ].join("\n"), ctx);
  return ctx;
}

function progressiveChats(t) {
  const summaries = [];
  const ctx = chats(t, async url => {
    if (!url.includes("view=summary")) return ctx.primary;
    const read = Promise.withResolvers();
    summaries.push(read);
    return read.promise;
  });
  vm.runInContext(readFileSync(new URL("../web/assets/thread_transcript.js", import.meta.url), "utf8"), ctx);
  return Object.assign(ctx, {
    bareSubagentId: String, mergeSubagents: rows => rows, firstScheduledTimestampMs: () => 0,
    primary: response(200, { threads: [{ id: "root", title: "Primary", permission_ceiling: "supervised" }],
      has_more: true, total: 87 }),
    poll: force => ctx.pollChatList("active", "/v1/threads?archived=false", force),
    summaries, child: response(200, { threads: [{ id: "kid", title: "Child", parent_thread_id: "root" }] })
  });
}

test("primary rows and pagination render before delayed child summaries", async t => {
  const ctx = progressiveChats(t);
  ctx.poll();
  await tick();
  assert.match(ctx.listEl.innerHTML, /Primary/);
  assert.match(ctx.listEl.innerHTML, /87 total/);
  assert.doesNotMatch(ctx.listEl.innerHTML, /Child/);
  ctx.summaries[0].resolve(ctx.child);
  await tick();
  assert.match(ctx.listEl.innerHTML, /data-chat-parent-tid="root"/);
  assert.equal(ctx.renderedThreads.get("root").thread.permission_ceiling, "supervised");
  assert.equal(ctx.renderedThreads.get("kid").title, "Child");
});

for (const failure of ["timeout", "503"]) {
  test("child " + failure + " retains the primary and previously loaded children", async t => {
    const ctx = progressiveChats(t);
    ctx.poll();
    ctx.summaries[0].resolve(ctx.child);
    await tick();
    const pending = ctx.poll();
    await tick();
    assert.match(ctx.listEl.innerHTML, /Child/);
    if (failure === "503") ctx.summaries[1].resolve(response(503));
    else t.mock.timers.tick(vm.runInContext("THREAD_FETCH_TIMEOUT_MS", ctx));
    await pending;
    await tick();
    assert.match(ctx.listEl.innerHTML, /Primary[\s\S]*Child/);
    assert.equal(ctx.banner.hidden, true);
    ctx.poll();
    ctx.summaries[2].resolve(response(200, []));
    await tick();
    assert.doesNotMatch(ctx.listEl.innerHTML, /Child/);
  });
}

test("failed background refresh leaves the rendered drawer alone", async t => {
  const ctx = progressiveChats(t);
  await ctx.poll();
  const previous = ctx.renderedThreads.get("root");
  ctx.primary = response(503);
  await ctx.poll();
  assert.equal(ctx.renderedThreads.get("root"), previous);
  assert.equal(ctx.banner.hidden, true);
});

test("failed Load more keeps rows, restores the button and offers Retry", async t => {
  const ctx = progressiveChats(t);
  let more;
  ctx.listEl.querySelector = selector => {
    if (selector === "[data-chat-tid]") return ctx.renderedThreads.get("root");
    if (selector === "[data-chat-threads-more]" && ctx.listEl.innerHTML.includes("data-chat-threads-more")) {
      more = Object.assign(new EventTarget(), { disabled: false });
      return more;
    }
    return null;
  };
  await ctx.poll();
  ctx.summaries[0].resolve(ctx.child);
  await tick();
  ctx.primary = response(503);
  more.dispatchEvent(new Event("click"));
  assert.equal(more.disabled, true);
  assert.match(more.textContent, /Loading threads/);
  await tick();
  assert.match(ctx.listEl.innerHTML, /Primary[\s\S]*Child/);
  assert.equal(more.disabled, false);
  assert.equal(ctx.banner.hidden, false);
  ctx.primary = response(200, [{ id: "root", title: "Recovered" }]);
  ctx.retry.dispatchEvent(new Event("click"));
  await tick();
  assert.equal(ctx.banner.hidden, true);
  assert.match(ctx.listEl.innerHTML, /Recovered/);
});

for (const force of [false, true]) {
  test("interaction retains child data during a " + (force ? "forced" : "background") + " poll", async t => {
    const ctx = progressiveChats(t);
    ctx.__fwLivePollEpoch = 0;
    await ctx.poll(force);
    ctx.__fwLivePollEpoch++;
    ctx.summaries[0].resolve(ctx.child);
    await tick();
    assert.ok(ctx.__fwAllThreads.some(row => row.id === "kid"));
    assert.equal(ctx.renderedThreads.has("kid"), force);
    if (!force) {
      await ctx.poll();
      assert.equal(ctx.renderedThreads.get("kid").title, "Child");
    }
  });
}

test("failed child summaries leave a successful empty primary list error-free", async t => {
  const ctx = progressiveChats(t);
  ctx.primary = response(200, { threads: [] });
  await ctx.poll(true);
  assert.equal(ctx.banner.hidden, true);
  ctx.summaries[0].resolve(response(503));
  await tick();
  assert.equal(ctx.banner.hidden, true);
});

test("late child summaries cannot amend a newer primary list", async t => {
  const ctx = progressiveChats(t);
  ctx.poll();
  await tick();
  ctx.primary = response(200, [{ id: "root", title: "Updated" }]);
  ctx.poll();
  await tick();
  ctx.summaries[0].resolve(ctx.child);
  await tick();
  assert.match(ctx.listEl.innerHTML, /Updated/);
  assert.doesNotMatch(ctx.listEl.innerHTML, /Child/);
});

for (const failure of ["hang", "503"]) {
  test("threads render during overlapping polls with delegates " + failure, async t => {
    let release, delegateSignal, count = 0;
    const ctx = chats(t, async (url, init) => {
      if (url.startsWith("/v1/delegates")) {
        delegateSignal = init.signal;
        return failure === "hang" ? hang() : response(503);
      }
      // The remote-work summary is a second read of the same route, not another list poll.
      if (url.includes("view=summary")) return response(200, []);
      count++;
      return new Promise(resolve => { release = resolve; });
    });
    const pending = ctx.fetchThreads();
    ctx.fetchThreads();
    ctx.fetchThreads(true);
    assert.equal(count, 1);
    release(response(200, { threads: [{ id: "ok", title: "Healthy thread" }] }));
    await pending;
    assert.match(ctx.listEl.innerHTML, /Healthy thread/);
    assert.equal(ctx.banner.hidden, true);
    if (failure === "hang") {
      t.mock.timers.tick(vm.runInContext("THREAD_FETCH_TIMEOUT_MS", ctx));
      await tick();
      assert.ok(delegateSignal.aborted);
      assert.match(ctx.listEl.innerHTML, /Healthy thread/);
    }
  });
}

for (const failure of ["503", "body timeout", "network", "malformed"]) {
  test("thread " + failure + " offers Retry and a successful retry clears it", async t => {
    let attempts = 0;
    const ctx = chats(t, async url => {
      if (url.startsWith("/v1/delegates")) return response(200, { delegates: [] });
      if (url.includes("view=summary")) return response(200, []);
      if (attempts++) return response(200, [{ id: "back", title: "Recovered" }]);
      if (failure === "malformed") return response(200, { threads: [null] });
      if (failure === "network") throw new Error("offline");
      return failure === "503" ? response(503) : { ok: true, json: hang };
    });
    const pending = ctx.fetchThreads();
    await tick();
    if (failure === "body timeout") t.mock.timers.tick(vm.runInContext("THREAD_FETCH_TIMEOUT_MS", ctx));
    await pending;
    assert.equal(ctx.banner.hidden, false);
    assert.doesNotMatch(ctx.listEl.innerHTML, /Loading threads/);
    ctx.retry.dispatchEvent(new Event("click"));
    await tick();
    assert.equal(attempts, 2);
    assert.equal(ctx.banner.hidden, true);
    assert.match(ctx.listEl.innerHTML, /Recovered/);
  });
}

test("online, bfcache restore, visibility and resume recover status and threads", async t => {
  const calls = [];
  const ctx = chats(t, async url => {
    calls.push(url.split("?")[0]);
    return response(200, { connected: true, threads: [], delegates: [] });
  });
  for (const [target, type, persisted] of [[ctx, "online"], [ctx, "pageshow", true],
    [ctx.document, "visibilitychange"], [ctx.document, "resume"]]) {
    calls.length = 0;
    target.dispatchEvent(Object.assign(new Event(type), { persisted }));
    t.mock.timers.tick(vm.runInContext("FW_RECONNECT_DEBOUNCE_MS", ctx));
    assert.ok(calls.includes("/v1/status") && calls.includes("/v1/threads"));
    await tick();
    assert.equal(ctx.status, "Connected");
  }
});

test("reconnect during stale status and thread reads queues just one fresh read of each", async t => {
  const status = [], threads = [];
  const ctx = chats(t, async url => {
    if (url.startsWith("/v1/delegates") || url.includes("view=summary")) return response(200, []);
    const pending = url === "/v1/status" ? status : threads;
    return new Promise((resolve, reject) => pending.push({ resolve, reject }));
  });
  ctx.isOrchVisible = () => true;
  ctx.refreshOrchLiveStatus();
  ctx.fetchThreads();
  const reconnect = () => {
    ctx.dispatchEvent(new Event("online"));
    ctx.dispatchEvent(Object.assign(new Event("pageshow"), { persisted: true }));
    ctx.document.dispatchEvent(new Event("resume"));
    t.mock.timers.tick(vm.runInContext("FW_RECONNECT_DEBOUNCE_MS", ctx));
  };
  reconnect();
  assert.deepEqual([status.length, threads.length], [1, 1]);
  status[0].reject(new Error("stale socket"));
  await tick();
  assert.deepEqual([status.length, threads.length], [2, 1]);
  threads[0].reject(new Error("stale socket"));
  await tick();
  assert.deepEqual([status.length, threads.length], [2, 2]);
  reconnect();
  status[1].resolve(response(200, { connected: true }));
  threads[1].resolve(response(200, [{ id: "fresh", title: "After resume" }]));
  await tick();
  assert.deepEqual([status.length, threads.length], [2, 2]);
  assert.equal(ctx.status, "Connected");
  assert.equal(ctx.banner.hidden, true);
  assert.match(ctx.listEl.innerHTML, /After resume/);
});

test("a slow schedule poll cannot overwrite a newer refresh", async t => {
  const pending = [];
  const ctx = chats(t, async url => {
    assert.equal(url, "/v1/schedules");
    return new Promise(resolve => pending.push(resolve));
  });
  vm.runInContext(between("let allSchedules = [];", "function normStatus") +
    between("async function fetchSchedulesForChats", "window.__fwRefreshChatThreadsList ="), ctx);
  const older = ctx.fetchSchedulesForChats();
  const newer = ctx.fetchSchedulesForChats(true);
  pending[1](response(200, { items: [{ id: "new" }] }));
  await newer;
  assert.equal(vm.runInContext("allSchedules[0].id", ctx), "new");
  pending[0](response(200, { items: [{ id: "old" }] }));
  await older;
  assert.equal(vm.runInContext("allSchedules[0].id", ctx), "new");
});

test("an uncertain prompt stays out of the offline queue and retries once in its original thread", async t => {
  const ctx = setup(t, async () => response(200));
  const receipt = { setAttribute() {}, append(button) { this.retry = button; } };
  const entry = { row: { querySelector: () => receipt, append() {} } };
  const sent = [], queued = [];
  ctx.document.createElement = () => new EventTarget();
  Object.assign(ctx, {
    navigator: { onLine: false }, draft: {}, inline: {}, stream: { contains: () => true },
    isAdhocRoutingActive: () => false, addEntry: () => entry, afterSendPaint() {}, jumpToLatest() {},
    setOrchSendRunning() {}, setStatus() {}, $: () => null, __fwActiveChatThreadId: "one",
    __fwPromotePendingPrompt: (...args) => queued.push(args),
    submitComposer: async (_, opts) => {
      sent.push([opts.promptId, opts.targetThreadId]);
      return sent.length === 1 ? { ok: false, networkError: true } : { ok: true };
    }
  });
  vm.runInContext(between("const liveDispatchKeys = new Set();", "window.__fwOrchAddEntry = addEntry;"), ctx);
  await ctx.dispatchLiveOrchPrompt("once", { promptId: "same-id" });
  assert.equal(queued.length, 0);
  assert.match(receipt.textContent, /Delivery unknown/);
  assert.equal(receipt.retry.textContent, "Retry");
  ctx.navigator.onLine = true;
  ctx.dispatchEvent(new Event("online"));
  ctx.dispatchEvent(new Event("fw:live-connected"));
  await tick();
  assert.deepEqual(sent, [["same-id", "one"]]);
  receipt.retry.dispatchEvent(new Event("click"));
  receipt.retry.dispatchEvent(new Event("click"));
  await tick();
  assert.deepEqual(sent, [["same-id", "one"], ["same-id", "one"]]);
  assert.equal(receipt.textContent, "Sent");
});

test("a successful response from before a thread edit cannot undo the edit", async t => {
  let release;
  const ctx = chats(t, async url => {
    if (url.startsWith("/v1/delegates")) return response(503);
    if (release) return response(200, [{ id: "one", title: "Edited" }]);
    return new Promise(resolve => { release = resolve; });
  });
  const first = ctx.fetchThreads();
  vm.runInContext("threadPolls.clear()", ctx);
  await ctx.fetchThreads(true);
  release(response(200, [{ id: "one", title: "Old title" }]));
  await first;
  assert.match(ctx.listEl.innerHTML, /Edited/);
  assert.doesNotMatch(ctx.listEl.innerHTML, /Old title/);
});

test("Overview distinguishes open from recent PRs and queue totals from previews", () => {
  const elements = { ragQueryText: {}, backlogSummaryText: {}, backlogQueueLabel: {},
    backlogBranchesList: {}, backlogQueueList: { appendChild() {} } };
  const ctx = vm.createContext({ $: id => elements[id], document: { createElement: () => ({}) }, escapeHtml: String });
  vm.runInContext(between("  const STALE_PR_WINDOW_MS", "  function buildCompanionLocalReply") +
    between("  function renderLiveOverviewStream", "  function applySwimlaneZoom"), ctx);
  ctx.renderLiveOverviewStream({ open_prs: { ok: true, count: 1, items: [{ updatedAt: "2020-01-01" }] },
    backlog: { staged_count: null, staged_branches: [], queue_count: 75, queue_items: [{ title: "preview" }] } });
  assert.match(elements.ragQueryText.textContent, /1 open PR · 0 recent/);
  assert.equal(elements.backlogSummaryText.textContent, "Backlog · Unknown staged · 75 queued");
  assert.match(elements.backlogQueueLabel.textContent, /75/);
  assert.match(elements.backlogBranchesList.innerHTML, /unavailable/);
  ctx.renderLiveOverviewStream({ open_prs: { ok: true, count: 2, items: [] }, backlog: null });
  assert.match(elements.ragQueryText.textContent, /unavailable/);
  assert.doesNotMatch(elements.backlogSummaryText.textContent, /0/);
  assert.match(elements.backlogQueueList.innerHTML, /unavailable/);
  ctx.renderLiveOverviewStream({ open_prs: { ok: true, items: [] }, backlog: { staged_count: 0, queue_count: 0 } });
  assert.match(elements.ragQueryText.textContent, /0 open PRs/);
  assert.match(elements.backlogSummaryText.textContent, /0 staged · 0 queued/);
});

test("live polls revalidate, and an unchanged snapshot keeps the last data", async t => {
  const sent = [];
  let next;
  const live = (status, data, tag) => ({ ...response(status, data), headers: { get: () => tag } });
  const ctx = setup(t, async (url, init) => { sent.push([url, init.headers?.["If-None-Match"]]); return next; });
  const poll = async (answer, url = "/v1/live") => { next = answer; return ctx.fwPanelRead(url); };
  const known = () => sent.at(-1)[1];

  const first = await poll(live(200, { n: 1 }, 'W/"a"'));
  assert.equal(known(), undefined);
  const unchanged = await poll(live(304, null, 'W/"a"'));
  assert.equal(known(), 'W/"a"');
  assert.equal(unchanged.data, first.data);
  assert.equal(unchanged.tag, 'W/"a"');
  assert.equal((await poll(live(200, { n: 2 }, 'W/"b"'))).data.n, 2);

  // A forced refresh and every other route stay unconditional.
  for (const url of ["/v1/live?refresh=1", "/v1/threads?limit=1"]) {
    await poll(live(200, {}, 'W/"other"'), url);
    assert.equal(known(), undefined, url);
  }
  await poll(live(304, null, 'W/"b"'));
  assert.equal(known(), 'W/"b"');
  ctx.fwPanelReadsInvalidate();
  await poll(live(200, { n: 3 }, 'W/"c"'));
  assert.equal(known(), undefined, "a mutation drops the baseline");
  // Without a baseline a 304 has nothing to return.
  ctx.fwPanelReadsInvalidate();
  await assert.rejects(poll(live(304, null, 'W/"c"')), /Unvalidated live response/);
  // A 304 must repeat the validator it confirms.
  await poll(live(200, { n: 4 }, 'W/"d"'));
  await assert.rejects(poll(live(304)), /Unvalidated live response/);
});

test("a 401 never replays a Request whose body was already sent", async t => {
  const calls = [];
  const ctx = setup(t, async input => {
    calls.push(typeof input === "string" ? input : input.url);
    return response(input === "/" ? 200 : 401);
  });
  ctx.document.getElementById = () => null;
  ctx.Request = class { constructor(url, bodyUsed) { this.url = url; this.bodyUsed = bodyUsed; } };
  const posts = () => calls.filter(url => url === "/v1/prompt").length;
  assert.equal((await ctx.fetch(new ctx.Request("/v1/prompt", true))).status, 401);
  assert.equal(posts(), 1);
  await ctx.fetch(new ctx.Request("/v1/prompt", false));
  assert.equal(posts(), 3);
});
