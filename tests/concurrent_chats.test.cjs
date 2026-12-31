const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("./support/web_page.cjs").dashboardPage();
function section(start, end) {
  const i = html.indexOf(start), j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return html.slice(i, j);
}

const START_MS = 10000;
const TICK_MS = 7000;

function element() {
  return {
    dataset: {}, style: {}, children: [], setAttribute() {}, addEventListener() {},
    set innerHTML(value) { this.children = []; },
    append(...nodes) { this.children.push(...nodes); },
    appendChild(node) { this.append(node); },
    replaceChildren(...nodes) { this.children = nodes; },
    remove() { this.removed = true; this.children = []; },
    querySelector(selector) {
      for (const child of this.children) {
        if (child?.className?.split(" ").includes(selector.slice(1))) return child;
        const match = child?.querySelector?.(selector);
        if (match) return match;
      }
    }
  };
}

// Several chats run at once, so every turn gets its own EventSource and its own timer.
function harness() {
  let now = START_MS;
  const stream = element();
  const sources = new Map();
  const timers = new Map();
  let nextTimer = 0;
  const window = {
    __fwActiveChatThreadId: "a", __fwOrchRunningThreadId: "a",
    EventSource: class {
      static OPEN = 1;
      constructor(url) {
        this.url = url; this.readyState = 1;
        const id = new URL(url, "http://x").searchParams.get("id");
        sources.set(id, this);
      }
      addEventListener(name, fn) { this[name] = fn; }
      close() { this.readyState = 2; }
    },
    fwOrbitEmitRealTrace() {},
    dispatchEvent({ type, detail }) {
      if (type === "fw:orch-working-state" && detail.active) this.PromptTraceStore.startPrompt(detail);
      if (type === "fw:orch-trace-event") this.PromptTraceStore.ingestEvent(detail);
    }
  };
  const ctx = vm.createContext({
    $: () => null,
    window, AbortSignal, AbortController, Date: class extends Date { static now() { return now; } },
    CustomEvent: class { constructor(type, { detail }) { Object.assign(this, { type, detail }); } },
    document: { createElement: element, createTextNode: String, hidden: true },
    stream, orchStream: stream, isDockedOrch: true, activeThreadId: "a", MAIN_CONSOLE_ID: "main", MAIN_CONSOLE_TITLE: "Main",
    titleEl: {}, orchTitleEl: {}, srcTagEl: {}, allThreads: [], archivedThreads: [], allSchedules: [], localThreadsCache: new Map(),
    isMainConsoleThread: () => false, renderThreadList() {}, setDrawerOpen() {},
    fetch: async url => ({ ok: true, json: async () => url.startsWith("/v1/threads/")
      ? { messages: [{ role: "user", content: "Hello" }] } : {} }),
    createEngCopyButton: element, getLiveRoutingTelemetry: () => ({ routeChip: "Auto" }),
    buildTraceRowElement: element, updateTraceRowElement() {}, ORCH_PAGE: { bottomGap: 0 },
    fwVisibleInterval(fn) { const id = ++nextTimer; timers.set(id, fn); return id; },
    fwStopInterval(id) { timers.delete(id); }
  });
  // The trace feed and thread loader call the page's real fwRecentWork and the chats workspace helpers.
  vm.runInContext(section("function fwRecentWork(host, work) {", "(function initFwChatsWorkspace() {") +
    section("  function esc(s) {", "  function setDrawerOpen(open) {") +
    section("  function normStatus(obj) {", "  function isCompletedStatus(st) {") +
    section("  function fwThreadMessageKind(role) {", "  window.__fwRecordLocalThreadMessage =") +
    section("function summarizeOneLine(text, maxLen)", "  wrapOrbitEmit();") + "wrapOrbitEmit();" +
    section("const fwWorkingTurns =", "function getTraceIconMeta(") +
    section("function syncOrchWorkingBubble(", "function syncRunningComposerButtons(") +
    require("./chat_thread_selection.cjs")(html) +
    require("./chat_thread_rows.cjs")(html) + section("let nativeT3 =", "window.__fwLoadChatThread =") +
    "let activePromptAbort = null;\n" +
    section("function stopActivePrompt(turn)", "window.fwSubmitProjectPrompt"), ctx);
  const start = (threadId, promptId) => {
    window.__fwOrchRunningThreadId = threadId;
    window.__fwActiveChatThreadId = threadId;
    ctx.fwBeginTurn(threadId, promptId, new AbortController());
    ctx.syncOrchWorkingBubble(true, promptId, threadId);
  };
  return { ctx, window, stream, timers, sources, store: window.PromptTraceStore, turns: window.__fwWorkingTurns, start,
    advance() { now += TICK_MS; for (const fn of [...timers.values()]) fn(); },
    emit(promptId, seq, event) { sources.get(promptId).trace({ type: "trace", lastEventId: String(seq), data: JSON.stringify(event) }); } };
}

const timerText = (turn) => turn.wrap.querySelector(".fw-work-timer").textContent;

test("a turn in thread A keeps running when thread B starts its own turn", () => {
  const { window, turns, sources, timers, start } = harness();
  start("a", "pa");
  const a = turns.get("a");
  const bubbleA = a.wrap, sourceA = sources.get("pa"), timerA = a.timerId, abortA = a.abortController;
  start("b", "pb");
  assert.equal(turns.size, 2);
  assert.equal(window.__fwOrchPromptActive, true);
  assert.equal(window.__fwWorkingTurn, turns.get("b"));
  assert.equal(turns.get("a"), a);
  assert.equal(a.wrap, bubbleA);
  assert.ok(!bubbleA.removed, "A's bubble is not removed");
  assert.equal(sourceA.readyState, 1, "A's EventSource stays open");
  assert.equal(a.timerId, timerA);
  assert.ok(timers.has(timerA), "A's timer keeps ticking");
  assert.equal(abortA.signal.aborted, false, "A's request is not aborted");
  assert.notEqual(sources.get("pb"), sourceA);
  assert.notEqual(a.abortController, turns.get("b").abortController);
});

test("a second turn on the same thread reuses that thread's single turn", () => {
  const { turns, start } = harness();
  start("a", "pa");
  const first = turns.get("a");
  start("a", "pa");
  assert.equal(turns.size, 1);
  assert.equal(turns.get("a"), first);
});

test("switching A, B and idle C keeps each live bubble and its own timer", async () => {
  const { ctx, window, stream, turns, start, advance } = harness();
  start("a", "pa");
  advance();
  start("b", "pb");
  const bubbleA = turns.get("a").wrap, bubbleB = turns.get("b").wrap;
  advance();
  assert.equal(timerText(turns.get("a")), "0m 14s");
  assert.equal(timerText(turns.get("b")), "0m 7s");

  await ctx.loadThread("a");
  assert.equal(window.__fwWorkingTurn, turns.get("a"));
  assert.equal(stream.children.at(-1), bubbleA);
  assert.ok(!stream.children.includes(bubbleB));

  const loadingB = ctx.loadThread("b");
  assert.equal(stream.children.at(-1), bubbleB, "reattach before the transcript request resolves");
  await loadingB;
  assert.equal(window.__fwWorkingTurn, turns.get("b"));
  assert.equal(stream.children.at(-1), bubbleB);
  assert.ok(!stream.children.includes(bubbleA));

  await ctx.loadThread("c");
  assert.equal(window.__fwWorkingTurn, null, "an idle thread shows no Stop state");
  assert.ok(!stream.children.includes(bubbleA) && !stream.children.includes(bubbleB));
  assert.equal(turns.size, 2, "both turns still run in the background");

  await ctx.loadThread("a");
  assert.equal(stream.children.at(-1), bubbleA);
  assert.equal(bubbleA.removed, undefined);
  assert.equal(timerText(turns.get("a")), "0m 14s", "A keeps its original start");
  assert.equal(turns.get("a").startedAt, START_MS);
  assert.equal(turns.get("b").startedAt, START_MS + TICK_MS);
});

test("Open in Full Chat selects the inspector target and preserves the previous active turn", async () => {
  const { ctx, window, turns, start } = harness();
  start("a", "pa");
  start("b", "pb");
  ctx.dlg = { open: true, close() { this.open = false; } };
  window.__fwLoadChatThread = ctx.loadThread;
  vm.runInContext(section("async function openThreadInFullChat(th)", "async function loadDetail("), ctx);
  await ctx.openThreadInFullChat({ thread_id: "a", title: "Thread A" });
  assert.equal(ctx.dlg.open, false);
  assert.equal(window.__fwActiveChatThreadId, "a");
  assert.equal(window.__fwWorkingTurn, turns.get("a"));
  assert.equal(turns.get("b").abortController.signal.aborted, false);
  const selected = [];
  window.__fwLoadChatThread = id => selected.push(id);
  ctx.openThreadInFullChat({ thread_id: "worker", delegate_id: "worker" });
  ctx.openThreadInFullChat({ thread_id: "t3:abc" });
  assert.deepEqual(selected, ["delegate:worker", "t3:abc"]);
});

test("the trace store follows the thread on screen and replays what it missed", async () => {
  const { ctx, store, start, emit } = harness();
  start("a", "pa");
  emit("pa", 1, { kind: "tool_call", title: "Get-ChildItem", status: "running" });
  start("b", "pb");
  emit("pb", 1, { kind: "tool_call", title: "Write-Output", status: "running" });
  emit("pa", 2, { kind: "tool_call", title: "Get-Date", status: "running" });
  assert.equal(store.getSnapshot().events.at(-1).title, "Write-Output");
  await ctx.loadThread("a");
  assert.deepEqual(Array.from(store.getSnapshot().events, (e) => e.title), ["Get-ChildItem", "Get-Date"]);
});

function deferredSends(ctx) {
  const { window, document } = ctx;
  const paints = [];
  const replies = Promise.withResolvers();
  Object.assign(ctx, {
    draft: {}, inline: {}, state: { attachments: [] }, demoRunning: false,
    addEntry: () => ({ row: document.createElement("article") }), jumpToLatest() {}, setStatus() {},
    updateGoalClarity() {}, syncRunningComposerButtons() {}, afterSendPaint: fn => paints.push(fn),
    fwReadThread: async () => ({ ok: false }), submitComposer: () => replies.promise
  });
  vm.runInContext(section("function setOrchSendRunning(", "window.__fwSyncComposerButtons =") +
    section("const liveDispatchKeys = new Set();", "const STEER_STATE_WAITING"), ctx);
  const send = (threadId, promptId, text) => {
    window.__fwActiveChatThreadId = threadId;
    return window.__fwOrchDispatchPrompt(text, { targetThreadId: threadId, promptId, skipEnsureThread: true });
  };
  return { send, paint: () => paints.splice(0).forEach(fn => fn()), replies };
}

test("delayed paints, adoption and polling keep each turn's own prompt", async () => {
  const { ctx, window, store, turns, advance } = harness();
  const { send, paint, replies } = deferredSends(ctx);
  const starts = [], polls = [];
  const dispatch = window.dispatchEvent.bind(window);
  window.dispatchEvent = event => {
    if (event.type === "fw:orch-working-state" && event.detail.active) {
      starts.push([event.detail.promptId, event.detail.prompt]);
    }
    if (event.type === "fw:orch-poll-snapshot") polls.push([event.detail.promptId, event.detail.prompt]);
    dispatch(event);
  };
  const a = send("a", "pa", "First prompt");
  const b = send("b", "pb", "Second prompt");
  paint();
  await new Promise(setImmediate);
  assert.deepEqual(starts, [["pa", "First prompt"], ["pb", "Second prompt"]]);
  assert.equal(store.getSnapshot().prompt, "Second prompt");
  await ctx.loadThread("a");
  assert.equal(store.getSnapshot().prompt, "First prompt");
  // An idle thread has no working turn. The trace store still follows A.
  await ctx.loadThread("c");
  ctx.document.hidden = false;
  advance();
  await new Promise(setImmediate);
  assert.deepEqual(polls, [["pb", "Second prompt"], ["pa", "First prompt"]]);
  await ctx.loadThread("b");
  assert.equal(store.getSnapshot().prompt, "Second prompt");
  replies.resolve({ ok: true });
  assert.equal((await a).ok, true);
  assert.equal((await b).ok, true);
  assert.equal(turns.size, 0);
  assert.equal(window.__fwLastPromptText, "");
});

test("returning to A before B's first paint keeps A's Timeline and poll stream", async t => {
  const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
  const { window } = new JSDOM('<div id="stream"></div>', { pretendToBeVisual: true });
  t.after(() => window.close());
  const { document } = window;
  const stream = document.getElementById("stream");
  const polls = [];
  window.addEventListener("fw:orch-poll-snapshot", e => polls.push([e.detail.promptId, e.detail.prompt]));
  const ctx = vm.createContext({
    window, document, stream, AbortSignal, AbortController, CustomEvent: window.CustomEvent,
    $: id => document.getElementById(id), ORCH_PAGE: { bottomGap: 0 },
    createEngCopyButton: () => document.createElement("button"),
    getLiveRoutingTelemetry: () => ({ routeChip: "Auto" }), syncStageAdhoc() {},
    fwVisibleInterval: fn => fn, fwStopInterval() {},
    fetch: async () => ({ ok: true, json: async () => ({}) })
  });
  vm.runInContext('const SVG_NS = "http://www.w3.org/2000/svg"; const offlineQueue = [];\n' +
    section("const ICON_PATHS = Object.freeze({", "/* ── Standalone Delegate Finished") +
    section('window.addEventListener("fw:orch-working-state"', 'window.addEventListener("fw:orch-prompt-finished"') +
    section("const fwWorkingTurns =", "function getTraceIconMeta(") +
    section("function syncOrchWorkingBubble(", "function syncRunningComposerButtons("), ctx);
  const { send, paint, replies } = deferredSends(ctx);
  const a = send("a", "pa", "First prompt");
  paint();
  const first = window.__fwWorkingTurn;
  const b = send("b", "pb", "Second prompt");
  const second = window.__fwWorkingTurn;
  stream.replaceChildren();
  window.__fwActiveChatThreadId = "a";
  stream.append(first.wrap);
  window.__fwAdoptWorkingTurn(first);
  paint();
  assert.equal(first.wrap.querySelectorAll(".fw-p3-view-toggle").length, 1);
  first.wrap.querySelector(".fw-p3-view-toggle").click();
  const timeline = first.wrap.querySelector(".fw-p3-timeline-host");
  assert.equal(timeline.hidden, false);
  assert.match(timeline.textContent, /Prompt: First prompt/);
  assert.doesNotMatch(timeline.textContent, /Second prompt/);
  assert.equal(window.PromptTraceStore.getSnapshot().prompt_id, "pa");
  await new Promise(setImmediate);
  assert.deepEqual(polls, [["pa", "First prompt"]]);
  window.__fwActiveChatThreadId = "b";
  stream.replaceChildren(second.wrap);
  window.__fwAdoptWorkingTurn(second);
  assert.equal(window.PromptTraceStore.getSnapshot().prompt, "Second prompt");
  assert.match(second.wrap.querySelector(".fw-p3-timeline-host").textContent, /Prompt: Second prompt/);
  replies.resolve({ ok: true });
  await Promise.all([a, b]);
});

test("stopping B aborts only B while A keeps streaming and completes cleanly", async () => {
  const { ctx, window, turns, sources, timers, start, emit } = harness();
  start("a", "pa");
  const a = turns.get("a");
  start("b", "pb");
  const b = turns.get("b");
  const sourceB = sources.get("pb"), timerB = b.timerId;
  window.__fwActiveChatThreadId = "b";

  assert.equal(ctx.stopActivePrompt(window.__fwWorkingTurn), true);
  assert.equal(b.abortController.signal.aborted, true);
  assert.equal(a.abortController.signal.aborted, false);

  // The request layer then ends B's turn through the same call the finished turn makes.
  ctx.syncOrchWorkingBubble(false, "pb", "b");
  assert.equal(turns.has("b"), false);
  assert.equal(sourceB.readyState, 2);
  assert.equal(timers.has(timerB), false);
  assert.equal(b.wrap.removed, true);
  assert.equal(window.__fwOrchPromptActive, true, "A is still running");
  assert.equal(sources.get("pa").readyState, 1);
  assert.ok(timers.has(a.timerId));

  emit("pa", 1, { kind: "tool_call", title: "Still going", status: "running" });
  assert.equal(a.accepted, true);

  ctx.syncOrchWorkingBubble(false, "pa", "a");
  assert.equal(turns.size, 0);
  assert.equal(window.__fwOrchPromptActive, false);
  assert.equal(sources.get("pa").readyState, 2);
});

test("A finishing in the background cleans up A without disturbing B's bubble or composer", async () => {
  const { ctx, window, stream, turns, sources, timers, store, start, emit, advance } = harness();
  start("a", "pa");
  const a = turns.get("a");
  const timerA = a.timerId;
  start("b", "pb");
  const b = turns.get("b");
  await ctx.loadThread("b");
  assert.equal(stream.children.at(-1), b.wrap);
  emit("pb", 1, { kind: "tool_call", title: "B step", status: "running" });

  ctx.syncOrchWorkingBubble(false, "pa", "a");
  assert.equal(turns.has("a"), false);
  assert.equal(sources.get("pa").readyState, 2, "A closes its own stream");
  assert.equal(timers.has(timerA), false, "A stops its own timer");
  assert.equal(a.wrap.removed, true);

  assert.equal(window.__fwWorkingTurn, b, "the viewed turn is B's");
  assert.equal(window.__fwOrchPromptActive, true);
  assert.equal(stream.children.at(-1), b.wrap, "B's bubble stays in place");
  assert.equal(b.wrap.removed, undefined);
  assert.equal(sources.get("pb").readyState, 1);
  assert.ok(timers.has(b.timerId));
  assert.equal(store.getSnapshot().events.at(-1).title, "B step", "B's trace is not closed by A ending");
  advance();
  assert.equal(timerText(b), "0m 7s");
});

test("a late end for an earlier prompt does not stop the newer turn on the same thread", () => {
  const { ctx, turns, start } = harness();
  start("a", "p2");
  ctx.syncOrchWorkingBubble(false, "p1", "a");
  assert.equal(turns.get("a")?.promptId, "p2");
});

test("the main console keeps its own turn alongside chat threads", () => {
  const { ctx, window, turns, start } = harness();
  start("", "pm");
  start("a", "pa");
  assert.deepEqual([...turns.keys()].sort(), ["__main__", "a"]);
  window.__fwActiveChatThreadId = "";
  assert.equal(window.__fwWorkingTurn.promptId, "pm");
  ctx.syncOrchWorkingBubble(false, "pm", "");
  assert.deepEqual([...turns.keys()], ["a"]);
});

test("the daemon still rejects a second prompt on the same thread", () => {
  const routes = require("node:fs").readFileSync(
    require("node:path").join(__dirname, "../rust/crates/fw-daemon/src/web_host_routes/prompt_api.rs"), "utf8");
  assert.match(routes, /thread_prompt_already_running/);
});

test("terminal error stops the dot and a changed thread key releases only the matching prompt", () => {
  const { start, emit, turns, ctx, sources } = harness();
  start("a", "pa");
  const a = turns.get("a");
  emit("pa", 1, { kind: "error", title: "cli_empty_output" });
  assert.equal(a.wrap.querySelector(".fw-gem-dot").className, "fw-gem-dot is-warn");
  start("b", "pb");
  ctx.syncOrchWorkingBubble(false, "pa", "b");
  assert.equal(turns.has("a"), false);
  assert.equal(sources.get("pa").readyState, 2);
  assert.equal(turns.get("b").promptId, "pb");
});
