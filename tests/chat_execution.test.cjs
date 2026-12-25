const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const path = require("node:path");
const read = name => fs.readFileSync(path.join(__dirname, "../web", name), "utf8");
const html = require("./support/web_page.cjs").dashboardPage();
function section(a, b) {
  const start = html.indexOf(a), end = html.indexOf(b, start);
  assert.ok(start >= 0 && end > start);
  return html.slice(start, end);
}
const status = section("function classifySubStatus", "</script>");
const execution = vm.runInNewContext(read("assets/chat_execution.js") + ";fwChatExecution");

test("working schedule refreshes changed output and summary in the same occurrence", async () => {
  const run = { occurrence_id: "o", status: "working", output: "first" };
  const streamEl = { _fwScheduleRun: { ...run }, querySelector: () => ({}) };
  const schedule = { id: "a", run_history: [run] };
  const refresh = [];
  const poll = vm.runInNewContext(section("function scheduleActivity(", "function collectScheduledItems(")
    + section("async function fetchSchedulesForChats(", "window.__fwRefreshChatThreadsList =")
    + ";fetchSchedulesForChats", {
    scheduleGeneration: 0, appliedScheduleGeneration: 0, streamEl, window: {}, THREAD_POLL_GRACE_MS: 1,
    activeThreadId: "schedule:a", isDockedOrch: false, syncRemoteWork() {}, updateFloatingPill() {}, activeFilter: "all",
    fetchChatList: async () => ({ items: [schedule] }), openScheduleAsThread(id, s) {
      refresh.push(id);
      streamEl._fwScheduleRun = { ...s.run_history[0] };
    }
  });
  await poll(false);
  run.output = "other";
  await poll(false);
  await poll(false);
  run.summary = "new";
  await poll(false);
  assert.deepEqual(refresh, ["a", "a"]);
});

test("turn usage preserves zero, excludes account quota and survives message metadata", () => {
  const meta = { provider: "codex", model: "sol", effort: "medium",
    usage: { input_tokens: 80, cached_input_tokens: 40, output_tokens: 0, account_quota_pct: 8 } };
  assert.equal(execution.label(meta), "codex · sol · medium · 80 input · 50% cached · 0 output · 80 total tokens");
  assert.equal(execution.label({ metadata: meta }), execution.label(meta));
  assert.equal(execution.usageLabel({ input_tokens: null, output_tokens: -1, quota_pct: 3 }), "");
  assert.equal(execution.usageLabel({ input_tokens: 3, cached_input_tokens: 0 }), "3 input · 0% cached");
  assert.equal(execution.usageLabel({ input_tokens: 2, cache_read_input_tokens: 6,
    cache_creation_input_tokens: 2, output_tokens: 2, cost_usd: 0.03 }),
    "10 input · 60% cached · 2 output · 12 total tokens · $0.03");
});

test("working trace replaces provider, model and effort on fallback", () => {
  const run = new Function("turn", "raw", [
    "const latestWorkSnapshot = null, fwViewedTurnKey = () => 1, cModel = {}; let fwResolvedRoute;",
    section("const FW_PROVIDER_LABELS =", "// Replace the pre-route guess"),
    'const kind = "status", title = "", detail = "";',
    section("const executedRoute = typeof fwRouteFromTraceEvent", 'const terminal = kind === "done"'),
    "return cModel.textContent;"
  ].join("\n"));
  const turn = { key: 1 };
  assert.equal(run(turn, { execution: { provider: "codex", model: "sol", effort: "medium" } }), "Codex · sol · medium");
  assert.equal(run(turn, { execution: { model: "astra" } }), "Codex · astra · medium");
  assert.equal(run(turn, { execution: { effort: "high" } }), "Codex · astra · high");
  assert.equal(run(turn, { execution: { provider: "claude", model: "opus" } }), "Claude · opus");
});

test("live aliases merge across sources, newest terminal wins and siblings stay distinct", () => {
  const merge = new Function(status + "return mergeSubagents")();
  const history = { id: "a", state: "completed", updated_at: "2026-01-01T01:00:00Z" };
  const live = { subagent_id: "a", thread_id: "child", state: "working", updated_at_ms: Date.parse("2026-01-01T02:00:00Z") };
  const rows = merge([live, history, { thread_id: "child", status: "completed" },
    { id: "b", state: "queued", parent_thread_id: "same" }]);
  assert.deepEqual(rows.map(r => r.status), ["working", "queued"]);
  assert.equal(merge([live, { ...history, updated_at: "2026-01-01T03:00:00Z" }])[0].status, "completed");
});

test("featured strip labels queued, running, error and terminal states independently", () => {
  const label = new Function(status + "return subStatusLabel")();
  assert.deepEqual(["queued","working","in_progress","failed","completed","cancelled",undefined]
    .map(state => label({ state })), ["Queued","Running","Running","Failed","Completed","Cancelled","Unknown"]);
  assert.match(html, /st\.textContent = subStatusLabel\(sub\)/);
});

test("T3, native delegates and Ad-Hoc flow through one live strip and worker list", async () => {
  const window = { __fwReadT3Subs: async () => [
    { subagent_id: "a", child_thread_id: "child", status: "running" },
    { subagent_id: "b", status: "queued" }
  ] };
  const allDelegates = [{ id: "a", state: "completed" }, { id: "old", state: "failed" }];
  const doc = { createElement() { return { children: [], append(...items) { this.children.push(...items); },
    appendChild(child) { this.children.push(child); }, addEventListener() {} }; } };
  const strip = { ...doc.createElement(), replaceChildren() { this.children = []; } };
  const ctx = vm.createContext({ window, document: doc, DELEGATE_LIST_URL: "/v1/delegates?limit=100", allDelegates, orchSubStrip: strip,
    orchFloatAgents: null, orchFloatQueue: null, orchThreadsLastActive: 0, orchThreadsLastCount: 0, syncOrchThreadsVisibility() {},
    fwTimedRequest: (_, fn) => fn(), adhocIso: () => "", normStatus: t => t.status,
    fwPanelRead: async url => ({ data: url.includes("delegates") ? { delegates: allDelegates } : { threads: [] } }),
    fetch: async () => ({ ok: true, json: async () => ({ threads: [{ id: "adhoc_1", status: "cancelled" }] }) })
  });
  vm.runInContext(status + section("let adhocSnapshot;", "function fwAfterPaint") + section("let stripRequest =", "const orchOpenBtn =")
    + section("function collectSubagentEntries", "function findSubagentById")
    + section("function isOpenWorker(item)", "function renderWorkerDetailPanel"), ctx);
  await window.__fwFetchSubs();
  assert.equal(window.__fwOrchSubagents.runningCount, 1);
  const labels = strip.children.map(card => card.children[0].children[1].textContent);
  assert.deepEqual(labels, ["Running ›", "Queued ›", "Failed ›"]);
  const workers = ctx.collectWorkersAndSubagents();
  assert.equal(workers.length, 4);
  assert.equal(workers.filter(ctx.isOpenWorker).length, 2);
  assert.equal(workers.find(w => w.status === "running").threadId, "t3:child");
  allDelegates.push({ id: "native", state: "working" }, { id: "new", state: "starting" },
    { id: "local-child", thread_id: "t3:child", state: "running" });
  await window.__fwFetchSubs();
  const snapshot = window.__fwOrchSubagents;
  assert.equal(snapshot.runningCount, 3);
  assert.equal(snapshot.subs.filter(s => s.status === "running").length, 3);
  assert.equal(ctx.collectWorkersAndSubagents().filter(w => w.threadId === "t3:child").length, 1);
});

test("Claude partial cache counts stay unknown and agy counts include explicit zero", () => {
  for (const partial of [{}, { cache_read_input_tokens: 3 }, { cache_creation_input_tokens: 2 },
    { cache_read_input_tokens: null, cache_creation_input_tokens: 0 }]) {
    const usage = { input_tokens: 5, output_tokens: 1, ...partial };
    assert.equal(execution.label({ provider: "claude", usage }), "claude · 1 output");
  }
  assert.equal(execution.usageLabel({ input_tokens: 8, cache_read_tokens: 2 }), "8 input · 25% cached");
  assert.equal(execution.usageLabel({ input_tokens: 8, cache_read_tokens: 0 }), "8 input · 0% cached");
});

test("the live chip never appends the picker effort to the executed route", () => {
  const ctx = vm.createContext({ window: {}, localStorage: { getItem: () => null },
    document: { getElementById: id => id === "orchTargetEffort" ? { textContent: "high" } : null } });
  vm.runInContext(section("const FW_PROVIDER_LABELS =", "    // Every chat thread owns at most one live turn"), ctx);
  for (const effort of ["high", "low", ""]) {
    ctx.route = { provider: "codex", model: "sol", effort };
    vm.runInContext("fwResolvedRoute = route", ctx);
    assert.equal(ctx.getLiveRoutingTelemetry().modelChip, "Auto → Codex · sol" + (effort ? " · " + effort : ""));
  }
});

test("bare child IDs merge with T3 navigation and retain nonblank metadata in either order", () => {
  const merge = new Function(status + "return mergeSubagents")();
  const t3 = { thread_id: "t3:child", provider: "codex", model: "sol", summary: "task", status: "running" };
  const native = { thread_id: "child", provider: "", model: " ", summary: "", state: "working" };
  for (const items of [[t3, native], [native, t3]]) {
    const rows = merge(items);
    assert.equal(rows.length, 1);
    const [row] = rows;
    assert.deepEqual([row.thread_id, row.provider, row.model, row.summary], ["t3:child", "codex", "sol", "task"]);
    assert.equal(row.updated_at_ms, undefined);
  }
  const [row] = merge([{ ...t3, updated_at_ms: 10 }, { ...native, updated_at_ms: 20, state: "completed" }]);
  assert.deepEqual([row.thread_id, row.status, row.updated_at_ms], ["t3:child", "completed", 20]);
});

test("Workers tab and manual refresh both request the combined source", () => {
  let refresh, calls = 0;
  const ctx = vm.createContext({ window: { __fwFetchSubs() { calls++; } }, sbMainTabs: null,
    sbSearchWrap: null, filterWrap: null, listEl: null, sbWorkersPane: null,
    syncScheduledSortBarVisibility() {}, syncThreadError() {}, renderWorkersTab() {}, fetchThreads() {},
    sbWorkersRefreshBtn: { addEventListener(_, listener) { refresh = listener; } } });
  vm.runInContext(section("function setSidebarTab(", "function isOpenWorker(")
    + section("if (sbWorkersRefreshBtn) {", "if (sbWorkersInspectorBtn) {"), ctx);
  ctx.setSidebarTab("threads");
  assert.equal(calls, 0);
  ctx.setSidebarTab("workers");
  assert.equal(calls, 1);
  refresh();
  assert.equal(calls, 2);
});

test("assistant messages omit empty execution metadata", () => {
  const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
  const { window } = new JSDOM("<main></main>");
  const stream = window.document.querySelector("main");
  window.fwChatExecution = execution;
  vm.runInNewContext(require("./chat_thread_rows.cjs")(html), {
    window, document: window.document, createReplyActivityDetails: () => null,
  });
  for (const model of ["", "sol"]) {
    stream.append(window.__fwCreateChatEntry(stream, "assistant", model || "Fleet Watch", "One", { model }, {}));
  }
  assert.equal(stream.querySelectorAll(".fw-md-usage").length, 1);
  assert.equal(stream.querySelector(".fw-md-usage").textContent, "sol");
  window.close();
});

test("schedule list without output polls only active detail and keeps the stream during refresh", async () => {
  let output = "first", reads = 0, finish, work;
  const run = { occurrence_id: "occ", status: "working" };
  const schedule = { id: "a", run_history: [run] };
  const streamEl = { children: [], replaceChildren() { this.children = []; },
    appendChild(row) { this.children.push(row); }, querySelector: () => work };
  const ctx = vm.createContext({
    window: {}, streamEl, MAIN_CONSOLE_ID: "main-console", isDockedOrch: false, titleEl: null, orchTitleEl: null, srcTagEl: null,
    document: { createElement: () => ({ dataset: {}, append() {} }) },
    scheduleGeneration: 0, appliedScheduleGeneration: 0, THREAD_POLL_GRACE_MS: 1,
    activeThreadId: "schedule:a", activeFilter: "all", updateFloatingPill() {}, syncRemoteWork() {},
    reattachWorkingTurn(_, active) { work = active; },
    fetchChatList: async url => {
      if (url === "/v1/schedules") return { items: [schedule] };
      reads++;
      if (reads === 2) await new Promise(resolve => { finish = resolve; });
      if (reads === 4) throw Error("temporary");
      return { schedule: { run_history: [{ ...run, output }] } };
    }
  });
  vm.runInContext(require("./chat_thread_selection.cjs")(html)
    + section("function scheduleActivity(", "function collectScheduledItems(")
    + section("function openScheduleAsThread(", "function collectSubagentEntries(")
    + section("async function fetchSchedulesForChats(", "window.__fwRefreshChatThreadsList ="), ctx);
  await ctx.openScheduleAsThread("a", schedule);
  const poll = async () => {
    await ctx.fetchSchedulesForChats(false);
    await new Promise(resolve => setImmediate(resolve));
  };
  const first = streamEl.children[0];
  streamEl.textContent = "first";
  await poll();
  await poll();
  assert.equal(reads, 2);
  assert.equal(streamEl.textContent, "first");
  finish();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(streamEl.children[0], first);
  output = "other";
  await poll();
  assert.equal(streamEl.children[0].dataset.rawMessage, "other");
  await poll();
  assert.equal(streamEl.children[0].dataset.rawMessage, "other");
  run.status = "completed";
  work = null;
  await poll();
  assert.equal(streamEl.children[0].dataset.streaming, "false");
  await poll();
  assert.equal(reads, 5);
  for (const status of ["pending", "running", "working", "streaming"]) {
    ctx.renderScheduleHistory(streamEl, { run_history: [{ status }] });
    assert.equal(streamEl.children[0].dataset.streaming, "true");
    assert.equal(streamEl.children[0].dataset.rawMessage, "Currently running…");
  }
});
