"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { ORBIS_PACING_MODES } = require("./pacing_modes_fixture.cjs");

const ROOT = path.join(__dirname, "..");
const html = fs.readFileSync(path.join(ROOT, "web", "index.html"), "utf8").replace(/\r\n/g, "\n");
const paceJs = fs.readFileSync(path.join(ROOT, "web", "assets", "pace_goal.js"), "utf8");
const transcriptJs = fs.readFileSync(path.join(ROOT, "web", "assets", "thread_transcript.js"), "utf8");

function section(start, end, from = 0) {
  const i = html.indexOf(start, from);
  assert.ok(i >= 0, `missing start marker: ${start}`);
  const j = html.indexOf(end, i + start.length);
  assert.ok(j > i, `missing end marker: ${end}`);
  return html.slice(i, j);
}

// ── BL-0015: Codex web quota 5h (300m) + 7d (10080m) slot mapping ──────────
function runBuildLiveProviders(data, nowMs) {
  const fnSrc = section("function buildLiveProviders(data) {", "  function buildLiveInbox(");
  const fmtSrc = section("function fmtPctOrUnknown(", "function buildLiveProviders(");
  const DateShim = class extends Date {
    constructor(...args) { super(...(args.length ? args : [nowMs])); }
    static now() { return nowMs; }
  };
  const win = { ORBIS_PACING_MODES, __fwColabControlsInit: true, __fwColabPacingFetching: true, __fwColabPacingCache: null };
  const ctx = vm.createContext({
    window: win,
    state: { providers: [] },
    Date: DateShim,
    document: { getElementById: () => null },
    fetch: async () => ({ ok: false }),
    fmtClockShort: (s) => (s ? "clk:" + s : "—"),
    fmtDateTimeShort: (s) => (s ? "dt:" + s : "—"),
    fmtDurShort: (s) => `${s}s`,
  });
  vm.runInContext(fmtSrc + fnSrc, ctx);
  const cards = ctx.buildLiveProviders(data);
  return { cards, codexCard: cards.find((p) => p.id === "codex"), codexProv: data.providers.codex };
}

test("BL-0015: Codex maps unique 300m -> 5h and 10080m -> 7d slots without dropping 5h or mislabeling weekly-only", () => {
  const nowSec = 1797300000;
  const nowMs = nowSec * 1000;

  // Dual-window Codex (300m primary + 10080m secondary)
  const dual = runBuildLiveProviders({
    status: {
      meters: {
        codex: {
          ok: true,
          source: "app-server",
          plan_type: "pro",
          five_hour_applicable: true,
          primary: { pct: 22, window_min: 300, resets_at: "2026-12-15T12:00:00Z", resets_at_epoch: nowSec + 3600 },
          secondary: { pct: 64, window_min: 10080, resets_at: "2026-12-20T00:00:00Z", resets_at_epoch: nowSec + 86400 * 3 },
        },
      },
    },
  }, nowMs);
  assert.equal(dual.codexProv.has_session_window, true);
  assert.equal(dual.codexProv.session_pct, 22);
  assert.equal(dual.codexProv.session_left_s, 3600);
  assert.equal(dual.codexProv.weekly_pct, 64);
  assert.equal(dual.codexProv.weekly_left_s, 86400 * 3);
  assert.equal(dual.codexCard.unknown, false);
  assert.equal(dual.codexCard.win5h, 22);
  assert.equal(dual.codexCard.win7d, 64);
  assert.equal(dual.codexCard.short, "5h Session");
  assert.equal(dual.codexCard.bar1NaText, null);
  assert.match(dual.codexCard.remainingText, /5h resets in 3600s/);
  assert.match(dual.codexCard.resetText, /5h clk:2026-12-15T12:00:00Z · 7d dt:2026-12-20T00:00:00Z/);

  // 300m-only primary must NOT be mapped to weekly_pct/win7d
  const fiveOnly = runBuildLiveProviders({
    status: {
      meters: {
        codex: {
          ok: true,
          primary: { pct: 31, window_min: 300, resets_at: "2026-12-15T12:00:00Z", resets_at_epoch: nowSec + 7200 },
        },
      },
    },
  }, nowMs);
  assert.equal(fiveOnly.codexProv.session_pct, 31);
  assert.equal(fiveOnly.codexProv.weekly_pct, null);
  assert.equal(fiveOnly.codexCard.unknown, false);
  assert.equal(fiveOnly.codexCard.win5h, 31);
  assert.equal(fiveOnly.codexCard.win7d, null);
  assert.equal(fiveOnly.codexCard.short, "5h Session");
  assert.equal(fiveOnly.codexCard.bar1NaText, null);

  // Confirmed weekly-only plan (five_hour_applicable === false) gets weekly-only label
  const weeklyOnly = runBuildLiveProviders({
    status: {
      meters: {
        codex: {
          ok: true,
          plan_type: "team",
          five_hour_applicable: false,
          primary: { pct: 48, window_min: 10080, resets_at: "2026-12-20T00:00:00Z", resets_at_epoch: nowSec + 86400 },
          secondary: null,
        },
      },
    },
  }, nowMs);
  assert.equal(weeklyOnly.codexProv.has_session_window, false);
  assert.equal(weeklyOnly.codexProv.session_pct, null);
  assert.equal(weeklyOnly.codexProv.weekly_pct, 48);
  assert.equal(weeklyOnly.codexCard.win5h, null);
  assert.equal(weeklyOnly.codexCard.win7d, 48);
  assert.equal(weeklyOnly.codexCard.short, "Session (7d plan)");
  assert.equal(weeklyOnly.codexCard.bar1NaText, "N/A (7d plan)");

  // Weekly window WITHOUT five_hour_applicable === false must NOT claim 7d-only plan
  const missingFlag = runBuildLiveProviders({
    status: {
      meters: {
        codex: {
          ok: true,
          primary: { pct: 48, window_min: 10080, resets_at: "2026-12-20T00:00:00Z", resets_at_epoch: nowSec + 86400 },
        },
      },
    },
  }, nowMs);
  assert.equal(missingFlag.codexCard.win5h, null);
  assert.equal(missingFlag.codexCard.win7d, 48);
  assert.equal(missingFlag.codexCard.short, "5h Session");
  assert.equal(missingFlag.codexCard.bar1NaText, null);

  // Ambiguous duplicate window_min slots fail closed
  const dupSlots = runBuildLiveProviders({
    status: {
      meters: {
        codex: {
          ok: true,
          primary: { pct: 10, window_min: 300, resets_at_epoch: nowSec + 3600 },
          secondary: { pct: 20, window_min: 300, resets_at_epoch: nowSec + 3600 },
        },
      },
    },
  }, nowMs);
  assert.equal(dupSlots.codexProv.session_pct, null);
  assert.equal(dupSlots.codexProv.weekly_pct, null);
  assert.equal(dupSlots.codexCard.unknown, true);
});

// ── BL-0016: Optimal Goal partial API rate divides by priced tokens only ────
async function runPaceGoal(byModel) {
  const resultsChildren = [];
  const fields = {
    profile: { value: "0", replaceChildren() {} },
    weight: { value: "75" },
    percent: { value: "" },
    budget: { value: "", valueAsNumber: NaN },
    volume: { value: "", valueAsNumber: NaN },
    custom: { value: "" },
  };
  const results = {
    replaceChildren(...nodes) { resultsChildren.splice(0, resultsChildren.length, ...nodes); },
  };
  const status = { textContent: "" };
  const form = {
    elements: fields,
    querySelector: (sel) => (sel === "[role=status]" ? status : (sel === "[data-recommendations]" ? results : null)),
  };
  const win = { FW_DEMO: false, FWX_DEMO: false, liveData: { providers: {} } };
  const ctx = vm.createContext({
    window: win,
    document: {
      hidden: false,
      getElementById: (id) => (id === "paceGoal" ? form : null),
      createElement: () => ({ textContent: "" }),
    },
    Option: function(text, value) { return { text, value }; },
    TextEncoder,
    localStorage: { getItem: () => null, setItem() {} },
    fwVisibleInterval() {},
    fetch: async (url) => {
      if (url === "/v1/toggles") {
        return { ok: true, json: async () => ({ pace_models: [{ provider: "codex", model: "gpt-6.3-astra", tier: "standard" }] }) };
      }
      if (url === "/v1/token-economics") {
        return { ok: true, json: async () => ({ available: true, by_model: byModel }) };
      }
      if (url === "/v1/loops/catalog") {
        return { ok: true, json: async () => ({ calibration: { fresh: true, scores: [] } }) };
      }
      return { ok: false };
    },
  });
  vm.runInContext(paceJs, ctx, {
    filename: path.join(ROOT, "web", "assets", "pace_goal.js"),
    importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER,
  });
  await new Promise((r) => setImmediate(r));
  await new Promise((r) => setImmediate(r));
  await win.refreshPaceGoalEvidence();
  return resultsChildren.find((n) => n.textContent.startsWith("Standard — "))?.textContent || "";
}

test("BL-0016: partial cost_complete=false divides priced_cost_usd by (processed_tokens - unpriced_tokens) and skips invalid", async () => {
  // Partial with valid unpriced_tokens: $10 over 2M total with 1M unpriced => $10/M (NOT $5/M)
  const partialLine = await runPaceGoal([{
    provider: "codex",
    model: "gpt-6.3-astra",
    totals: { cost_complete: false, priced_cost_usd: 10, processed_tokens: 2_000_000, unpriced_tokens: 1_000_000 },
  }]);
  assert.match(partialLine, /\$10\/M \(priced subset\)/);
  assert.doesNotMatch(partialLine, /\$5\/M/);

  // Partial missing unpriced_tokens -> skip estimate
  const missingUnpriced = await runPaceGoal([{
    provider: "codex",
    model: "gpt-6.3-astra",
    totals: { cost_complete: false, priced_cost_usd: 10, processed_tokens: 2_000_000 },
  }]);
  assert.match(missingUnpriced, /No eligible route/);
  assert.doesNotMatch(missingUnpriced, /API estimate/);

  // Partial where all tokens are unpriced (processed - unpriced === 0) -> skip estimate
  const zeroPriced = await runPaceGoal([{
    provider: "codex",
    model: "gpt-6.3-astra",
    totals: { cost_complete: false, priced_cost_usd: 10, processed_tokens: 1_000_000, unpriced_tokens: 1_000_000 },
  }]);
  assert.match(zeroPriced, /No eligible route/);

  // Partial with negative unpriced_tokens -> skip estimate
  const negUnpriced = await runPaceGoal([{
    provider: "codex",
    model: "gpt-6.3-astra",
    totals: { cost_complete: false, priced_cost_usd: 10, processed_tokens: 1_000_000, unpriced_tokens: -100 },
  }]);
  assert.match(negUnpriced, /No eligible route/);

  // Complete cost_complete=true divides total_cost_usd by processed_tokens
  const completeLine = await runPaceGoal([{
    provider: "codex",
    model: "gpt-6.3-astra",
    totals: { cost_complete: true, total_cost_usd: 12, processed_tokens: 2_000_000, unpriced_tokens: 0 },
  }]);
  assert.match(completeLine, /\$6\/M/);
  assert.doesNotMatch(completeLine, /priced subset/);
});

// ── BL-0042: Sidebar full native fetch + summary+children merge, nested toggleable child rows, clean open ──
test("BL-0042: active polling preserves native .messages for bubble poll while merging summary+children rows with 400 fallback", async () => {
  const fetchSrc = section("  const THREAD_FETCH_TIMEOUT_MS = 12000;", "  threadError.querySelector");
  assert.doesNotMatch(fetchSrc, /["']\/v1\/threads\?limit=/, "no legacy raw /v1/threads?limit= literal");
  assert.match(fetchSrc, /V1_ROUTES/);

  const makeCtx = (fetchImpl) => {
    const bubblePayloads = [];
    const win = {
      V1_ROUTES: { getThreads: "/v1/threads" },
      __fwLivePollEpoch: 1,
      __fwLastUserInteractionMs: 0,
      __fwMessageBubblePoll: (items) => bubblePayloads.push(items),
    };
    const ctx = vm.createContext({
      window: win,
      document: { getElementById: () => ({ hidden: true }) },
      listEl: { hidden: false },
      searchInput: null,
      activeFilter: "all",
      activeThreadId: "main-console",
      MAIN_CONSOLE_ID: "main-console",
      THREAD_LIST_LIMIT: 60,
      mainConsoleDefaultApplied: true,
      allThreads: [],
      archivedThreads: [],
      allDelegates: [],
      delegatesLoadedOnce: false,
      fwTimedRequest: (_ms, fn) => fn(undefined),
      fwPanelRead: async () => ({ data: { delegates: [] } }),
      withMainConsole: (x) => x,
      mergeAdhocThreads: (x) => x,
      isMainConsoleThread: () => false,
      renderThreadList() {},
      updateFloatingPill() {},
      fetchSchedulesForChats() {},
      syncRemoteWork() {},
      loadThread() {},
      fetch: fetchImpl,
    });
    vm.runInContext(fetchSrc + "\nthis._api = { buildThreadsListRequest, fetchThreads };", ctx);
    return { ctx, win, bubblePayloads };
  };

  // Case 1: Both full-view and summary+children succeed -> native .messages preserved, child/delegate rows merged
  const calls1 = [];
  const nativeMsgs = [{ id: "m1", role: "assistant", content: "Done" }];
  const { ctx: ctx1, win: win1, bubblePayloads: bubbles1 } = makeCtx(async (url) => {
    calls1.push(url);
    if (url.includes("include_children=1")) {
      return {
        ok: true,
        status: 200,
        json: async () => ({
          threads: [
            { id: "thr_1", title: "Root (summary without messages)" },
            { id: "delegate:run_1", parent_thread_id: "thr_1", title: "Delegate Worker", source: "delegate", delegate_id: "run_1" },
            { id: "t3:child-1", parent_thread_id: "thr_1", title: "T3 Child", source: "t3" },
          ],
        }),
      };
    }
    return {
      ok: true,
      status: 200,
      json: async () => ({
        threads: [{ id: "thr_1", title: "Root", messages: nativeMsgs }],
      }),
    };
  });

  const activeReq = ctx1._api.buildThreadsListRequest(false);
  assert.equal(activeReq.url, "/v1/threads?limit=60&archived=false");
  assert.equal(activeReq.childrenUrl, "/v1/threads?view=summary&include_children=1&archived=false");
  assert.equal(ctx1._api.buildThreadsListRequest(true).url, "/v1/threads?limit=60&archived=true");

  await ctx1._api.fetchThreads(true);
  assert.ok(calls1.includes("/v1/threads?limit=60&archived=false"));
  assert.ok(calls1.includes("/v1/threads?view=summary&include_children=1&archived=false"));

  assert.equal(bubbles1.length, 1);
  const bubbleRoot = bubbles1[0].find((t) => t.id === "thr_1");
  assert.deepEqual(bubbleRoot?.messages, nativeMsgs, "__fwMessageBubblePoll must receive native .messages");
  assert.equal(bubbleRoot?.title, "Root", "summary row must not overwrite full native row");
  assert.ok(win1.__fwAllThreads.some((t) => t.id === "delegate:run_1" && t.parent_thread_id === "thr_1"));
  assert.ok(win1.__fwAllThreads.some((t) => t.id === "t3:child-1" && t.parent_thread_id === "thr_1"));

  // Case 2: summary+children returns 400 -> gracefully skips children while keeping full native list intact
  const { win: win2, ctx: ctx2, bubblePayloads: bubbles2 } = makeCtx(async (url) => {
    if (url.includes("include_children=1")) {
      return { ok: false, status: 400, json: async () => ({ error: { code: "unknown_query_parameter" } }) };
    }
    return { ok: true, status: 200, json: async () => ({ threads: [{ id: "thr_1", title: "Root", messages: nativeMsgs }] }) };
  });
  await ctx2._api.fetchThreads(true);
  assert.equal(bubbles2.length, 1);
  assert.deepEqual(bubbles2[0][0].messages, nativeMsgs);
  assert.equal(win2.__fwAllThreads.length, 1);
});

test("BL-0042: nested child rows render for delegate & T3 children, survive ephemeral cap, toggle cleanly, and open", async () => {
  const win = { __fwT3Threads: [{ id: "t3:parent-t3", title: "T3 Parent", source: "t3" }] };
  const nestedCtx = vm.createContext({ window: win, document: {} });
  vm.runInContext(transcriptJs, nestedCtx);
  win.fwThreadTranscript = nestedCtx.fwThreadTranscript;

  const drawerSrc =
    section("  function normStatus(obj) {", "  function collectRunningIdSet() {") +
    section("  let lastThreadMarkup = \"\";", "  function openScheduleAsThread(");

  const listeners = new Map();
  let lastHtml = "";
  const listEl = {
    get innerHTML() { return lastHtml; },
    set innerHTML(v) { lastHtml = v; listeners.clear(); },
    querySelector: () => null,
    querySelectorAll: (sel) => {
      if (sel === "[data-chat-toggle-children]") {
        const out = [];
        for (const m of lastHtml.matchAll(/data-chat-toggle-children="([^"]+)"/g)) {
          const pid = m[1];
          const el = {
            getAttribute: (k) => (k === "data-chat-toggle-children" ? pid : null),
            addEventListener: (ev, fn) => listeners.set(`toggle:${pid}:${ev}`, fn),
          };
          out.push(el);
        }
        return out;
      }
      if (sel === "[data-chat-tid]") {
        const out = [];
        for (const m of lastHtml.matchAll(/data-chat-tid="([^"]+)"/g)) {
          const tid = m[1];
          const el = {
            dataset: { chatTid: tid },
            getAttribute: (k) => (k === "data-chat-tid" ? tid : null),
            addEventListener: (ev, fn) => listeners.set(`row:${tid}:${ev}`, fn),
          };
          out.push(el);
        }
        return out;
      }
      return [];
    },
  };

  const opened = [];
  const oldIso = "2026-01-01T00:00:00Z";
  const allThreads = [
    { id: "thr_parent", title: "Parent Root", pinned: true, updated_at: oldIso },
    { id: "delegate:run_1", parent_thread_id: "thr_parent", title: "Delegate Worker", source: "delegate", delegate_id: "run_1", status: "completed", updated_at: oldIso },
    { id: "t3:child-t3", parent_thread_id: "t3:parent-t3", title: "T3 Subagent", source: "t3", status: "running", updated_at: oldIso },
  ];
  const ctx = vm.createContext({
    window: win,
    listEl,
    activeFilter: "all",
    activeThreadId: "",
    MAIN_CONSOLE_ID: "main-console",
    MAIN_CONSOLE_TITLE: "Main Console",
    THREAD_LIST_LIMIT: 60,
    pendingThreadPress: null,
    renderedThreads: new Map(),
    allThreads,
    archivedThreads: [],
    allDelegates: [],
    allSchedules: [],
    collectRunningIdSet: () => new Set(),
    collectSubagentEntries: () => [],
    classifySubStatus: () => ({ bucket: "completed" }),
    isMainConsoleThread: (t) => (t?.id || t?.thread_id) === "main-console",
    isScheduledThreadRecord: () => false,
    bareSubagentId: (id) => String(id || "").replace(/^delegate:/, ""),
    mergeSubagents: (list) => list,
    firstScheduledTimestampMs: (...vals) => {
      for (const v of vals) {
        const t = typeof v === "number" ? v : Date.parse(String(v || ""));
        if (Number.isFinite(t)) return t;
      }
      return 0;
    },
    esc: (s) => String(s ?? ""),
    t3Recent() {},
    setDrawerOpen() {},
    loadThread: (tid) => opened.push(tid),
  });
  vm.runInContext(drawerSrc + "\nthis.renderThreadList = renderThreadList;", ctx);

  // Initial render: both delegate & T3 children appear nested under their parents despite old timestamps
  ctx.renderThreadList(allThreads, false);
  const renderedIds = () => [...lastHtml.matchAll(/data-chat-tid="([^"]+)"/g)].map((m) => m[1]);
  const idsOpen = renderedIds();
  assert.ok(idsOpen.includes("thr_parent"));
  assert.ok(idsOpen.includes("delegate:run_1"), "delegate child must appear");
  assert.ok(idsOpen.includes("t3:parent-t3"), "T3 parent of child must be brought in");
  assert.ok(idsOpen.includes("t3:child-t3"), "T3 child must appear");
  assert.equal(idsOpen.indexOf("delegate:run_1"), idsOpen.indexOf("thr_parent") + 1, "delegate child nested under parent");
  assert.equal(idsOpen.indexOf("t3:child-t3"), idsOpen.indexOf("t3:parent-t3") + 1, "T3 child nested under T3 parent");
  assert.match(lastHtml, /is-child-thread[^>]*data-chat-tid="delegate:run_1"[^>]*data-chat-parent-tid="thr_parent"/);
  const toggleRe = new RegExp(
    '<div class="fw-chats-thread-wrap"><button class="fw-chats-thread-item[^"]*"[^>]*' +
    'data-chat-tid="thr_parent"[^>]*>[\\s\\S]*?</button>' +
    '<button type="button" class="tag fw-chats-children-toggle" ' +
    'data-chat-toggle-children="thr_parent" aria-expanded="true"'
  );
  assert.match(lastHtml, toggleRe);

  // Clicking toggle collapses thr_parent's children without opening thr_parent
  let stopped = false, prevented = false;
  listeners.get("toggle:thr_parent:click")({
    stopPropagation() { stopped = true; },
    preventDefault() { prevented = true; },
  });
  assert.equal(stopped, true);
  assert.equal(prevented, true);
  assert.deepEqual(opened, []);
  const idsCollapsed = renderedIds();
  assert.ok(idsCollapsed.includes("thr_parent"));
  assert.equal(idsCollapsed.includes("delegate:run_1"), false, "collapsed child must be hidden");
  assert.ok(idsCollapsed.includes("t3:child-t3"), "other parent's children remain visible");
  assert.match(lastHtml, /data-chat-toggle-children="thr_parent"[^>]*aria-expanded="false"/);

  // Clicking toggle again expands thr_parent's children
  listeners.get("toggle:thr_parent:click")({ stopPropagation() {}, preventDefault() {} });
  assert.ok(renderedIds().includes("delegate:run_1"));

  // Clicking child rows opens both delegate and T3 child threads cleanly
  listeners.get("row:delegate:run_1:click")();
  listeners.get("row:t3:child-t3:click")();
  assert.deepEqual(opened, ["delegate:run_1", "t3:child-t3"]);
});

test("BL-0042: loadThread opens delegate child from summary list via V1_ROUTES.getDelegatesId or summary fallback", async () => {
  const loadSrc = section("  async function loadThread(tid, bubbleReplies, t3Thread, opts) {", "  window.__fwLoadChatThread = loadThread;");
  const fetched = [];
  const rendered = [];
  const win = { V1_ROUTES: { getDelegatesId: "/v1/delegates/{id}" } };
  const makeCtx = (fetchImpl) => {
    const ctx = vm.createContext({
      window: win,
      document: { getElementById: () => ({ classList: { contains: () => true } }) },
      AbortController,
      activeThreadId: "main-console",
      MAIN_CONSOLE_ID: "main-console",
      allThreads: [{ id: "delegate:run_7", parent_thread_id: "thr_1", title: "Review PR", source: "delegate", delegate_id: "run_7", status: "completed" }],
      archivedThreads: [],
      allSchedules: [],
      t3Snapshot: [],
      t3Page: [],
      localThreadsCache: new Map(),
      isDockedOrch: false,
      orchStream: null,
      streamEl: { textContent: "" },
      titleEl: {},
      orchTitleEl: {},
      srcTagEl: {},
      setDrawerOpen() {},
      saveMainConsoleSnapshot() {},
      clearThreadLoad() {},
      setActiveChatThread(id) { ctx.activeThreadId = id; },
      renderThreadList() {},
      findSubagentById: () => null,
      renderSubagentThreadFallback: (sub) => { rendered.push(sub); return true; },
      loadV1Routes: async () => win.V1_ROUTES,
      fetch: fetchImpl,
    });
    vm.runInContext(loadSrc + "\nthis.loadThread = loadThread;", ctx);
    return ctx;
  };

  // Fetches delegate detail via V1_ROUTES.getDelegatesId when not yet in allDelegates
  const ctx1 = makeCtx(async (url) => {
    fetched.push(url);
    return { ok: true, json: async () => ({ delegate: { id: "run_7", title: "Review PR", output: "LGTM", parent_thread_id: "thr_1" } }) };
  });
  await ctx1.loadThread("delegate:run_7");
  assert.deepEqual(fetched, ["/v1/delegates/run_7"]);
  assert.equal(rendered.length, 1);
  assert.equal(rendered[0].output, "LGTM");

  // Falls back to summary child row if detail endpoint fails
  const ctx2 = makeCtx(async () => ({ ok: false, status: 404 }));
  await ctx2.loadThread("delegate:run_7");
  assert.equal(rendered.length, 2);
  assert.equal(rendered[1].id, "delegate:run_7");
});

test("t3Recent anchors on .fw-chats-thread-wrap when pinned thread has subthreads and never blocks click binding", () => {
  const t3RecentSrc = section("  function t3Recent() {", "  function t3Render() {");
  const inserted = [];
  const nextSiblingSentinel = { id: "after-wrap" };
  const listEl = {
    children: [],
    prepend(...nodes) { inserted.push({ op: "prepend", nodes }); },
    insertBefore(node, before) {
      if (before !== nextSiblingSentinel && before !== null) {
        throw new Error("NotFoundError: reference node is not a child of listEl");
      }
      inserted.push({ op: "insertBefore", node, before });
    },
    querySelectorAll(sel) {
      if (sel === "[data-t3-recent]") return [];
      if (sel === '[data-chat-pinned="1"]') return [pinnedBtn];
      if (sel === "[data-chat-tid]:not([data-t3-recent])") return [pinnedBtn];
      return [];
    },
    querySelector() { return null; },
  };
  const wrapEl = {
    parentNode: listEl,
    nextSibling: nextSiblingSentinel,
    nextElementSibling: nextSiblingSentinel,
  };
  const pinnedBtn = {
    dataset: { chatTid: "thr_pinned" },
    parentNode: wrapEl,
    nextSibling: { id: "toggle-btn-inside-wrap" },
    nextElementSibling: { id: "toggle-btn-inside-wrap" },
    closest(sel) { return sel === ".fw-chats-thread-wrap" ? wrapEl : null; },
  };
  const ctx = vm.createContext({
    window: {},
    listEl,
    searchInput: { value: "" },
    activeFilter: "all",
    T3_RECENT_ROWS: 5,
    THREAD_LIST_LIMIT: 50,
    t3Page: [{ id: "t3-recent-1", title: "Recent T3", status: "completed" }],
    t3RunningThreads: () => [],
    bareSubagentId: (id) => String(id || ""),
    isScheduledThreadRecord: () => false,
    t3Row: (t) => ({ id: "row:" + t.id, dataset: {} }),
    loadThread() {},
  });
  vm.runInContext(t3RecentSrc + "\nthis.t3Recent = t3Recent;", ctx);
  ctx.t3Recent();
  assert.equal(inserted.length, 1);
  assert.equal(inserted[0].op, "insertBefore");
  assert.equal(inserted[0].before, nextSiblingSentinel);

  // Verify renderThreadList binds [data-chat-tid] click listeners before calling t3Recent()
  const renderSrc = section("  function renderThreadList(", "  function openScheduleAsThread(");
  const clickBindIdx = renderSrc.indexOf('listEl.querySelectorAll("[data-chat-tid]").forEach');
  const postRenderT3RecentIdx = renderSrc.lastIndexOf("if (!isSearch) t3Recent();");
  assert.ok(clickBindIdx > 0 && postRenderT3RecentIdx > clickBindIdx,
    "t3Recent() must run after [data-chat-tid] click handlers are attached");
});
