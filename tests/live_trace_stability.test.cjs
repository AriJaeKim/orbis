const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");
function section(start, end) {
  const i = html.indexOf(start), j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return html.slice(i, j);
}

function element() {
  return {
    dataset: {}, style: {}, children: [], setAttribute() {}, addEventListener() {},
    set innerHTML(value) { this.children = []; },
    append(...nodes) { this.children.push(...nodes); },
    appendChild(node) { this.append(node); },
    replaceChildren(...nodes) { this.children = nodes; },
    remove() { this.removed = true; },
    querySelector(selector) {
      for (const child of this.children) {
        if (child?.className?.split(" ").includes(selector.slice(1))) return child;
        const match = child?.querySelector?.(selector);
        if (match) return match;
      }
    }
  };
}

function harness() {
  let now = 10000;
  const stream = element();
  const window = {
    __fwActiveChatThreadId: "a", __fwOrchRunningThreadId: "a",
    EventSource: class {
      static OPEN = 1;
      constructor() { window.source = this; this.readyState = 1; }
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
    window, AbortSignal, Date: class extends Date { static now() { return now; } },
    CustomEvent: class { constructor(type, { detail }) { Object.assign(this, { type, detail }); } },
    document: { createElement: element, createTextNode: String, hidden: true },
    stream, orchStream: stream, isDockedOrch: true, activeThreadId: "a", MAIN_CONSOLE_ID: "main", MAIN_CONSOLE_TITLE: "Main",
    titleEl: {}, orchTitleEl: {}, srcTagEl: {}, allThreads: [], archivedThreads: [], allSchedules: [], localThreadsCache: new Map(),
    isMainConsoleThread: () => false, renderThreadList() {}, setDrawerOpen() {},
    fetch: async url => ({ ok: true, json: async () => url.startsWith("/v1/threads/")
      ? { messages: [{ role: "user", content: "Hello" }] } : {} }),
    createEngCopyButton: element, getLiveRoutingTelemetry: () => ({ routeChip: "Auto" }),
    buildTraceRowElement: element, updateTraceRowElement() {}, ORCH_PAGE: { bottomGap: 0 },
    fwVisibleInterval(fn) { window.tick = fn; return 1; }, fwStopInterval() {}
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
    section("let nativeT3 =", "window.__fwLoadChatThread ="), ctx);
  ctx.syncOrchWorkingBubble(true, "p");
  return { ctx, window, stream, store: window.PromptTraceStore,
    advance() { now += 7000; window.tick(); },
    emit(seq, event) { window.source.trace({ type: "trace", lastEventId: String(seq), data: JSON.stringify(event) }); } };
}

test("native navigation keeps the original bubble, timer and detached live subscription until completion", async () => {
  const { ctx, window, stream, advance, emit, store } = harness();
  const bubble = window.__fwWorkingTurn.wrap;
  await ctx.loadThread("b");
  assert.ok(!stream.children.includes(bubble));
  advance();
  emit(1, { kind: "tool_call", title: "Get-ChildItem", status: "running" });
  await ctx.loadThread("a");
  assert.equal(stream.children.length, 2);
  assert.equal(stream.children.at(-1), bubble);
  assert.equal(bubble.querySelector(".fw-work-timer").textContent, "0m 7s");
  assert.equal(store.getSnapshot().events[0].title, "Get-ChildItem");
  ctx.syncOrchWorkingBubble(false);
  await ctx.loadThread("a");
  assert.ok(!stream.children.includes(bubble));
});

test("SSE and snapshot replay share one cursor and keep the original start", async () => {
  const { ctx, store, emit, window, advance } = harness();
  const fallback = { kind: "status", title: "Fallback to antigravity", status: "running" };
  emit(1, fallback);
  emit(2, { ...fallback, detail: "retry" });
  await new Promise(setImmediate);
  window.source.close();
  ctx.fetch = async url => {
    if (!url.includes("trace?id=p&after=2")) return { ok: false };
    return { ok: true, json: async () => ({ prompt_id: "p", found: true, next_index: 4,
      events: [{ kind: "status", title: "Running antigravity CLI", status: "running" },
        { kind: "status", title: "Session \u00b7 model", status: "running" }] }) };
  };
  ctx.document.hidden = false;
  window.tick();
  await new Promise(setImmediate);
  ctx.document.hidden = true;
  advance();
  store.startPrompt({ promptId: "p" });
  emit(1, fallback);
  const snap = store.getSnapshot();
  assert.equal(snap.started_at_ms, 10000);
  assert.deepEqual(Array.from(snap.events, e => e.status), ["done", "done", "running"]);
});

test("named, anonymous and out-of-order tool results update the original rows", () => {
  const { store, emit } = harness();
  emit(1, { kind: "tool_call", title: "Get-ChildItem", call_id: "one" });
  emit(2, { kind: "tool_call", title: "Get-CimInstance", call_id: "two" });
  emit(3, { kind: "tool_result", title: "tool", call_id: "two", detail: "output" });
  emit(4, { kind: "tool_result", title: "tool", status: "ok" });
  emit(5, { kind: "tool_call", title: "Get-ChildItem" });
  emit(6, { kind: "tool_result", title: "Get-ChildItem", status: "error" });
  assert.deepEqual(Array.from(store.getSnapshot().events, e => [e.title, e.status, e.detail]),
    [["Get-ChildItem", "done", ""], ["Get-CimInstance", "done", "output"], ["Get-ChildItem", "error", ""]]);
});

test("delegate labels take precedence over generated identifiers", () => {
  const { ctx } = harness();
  assert.equal(ctx.delegateTitle({ title: "del_faa74", label: "Check mobile rendering" }, "del_faa74"), "Check mobile rendering");
});

test("an acknowledged turn recovers its saved reply without resending the prompt", async () => {
  const { ctx, emit, window } = harness();
  emit(1, { kind: "status", title: "Running CLI" });
  const turn = window.__fwWorkingTurn;
  assert.equal(turn.accepted, true);
  ctx.fetch = async (url, options) => {
    assert.equal(options.method, undefined);
    return { ok: true, json: async () => url === "/v1/prompt/trace?id=p&after=1"
      ? { prompt_id: "p", found: true, done: true, events: [], next_index: 1 }
      : { messages: [{ role: "user", content: "Hello" },
          { role: "assistant", content: "Answer", id: "reply", created_at: new Date(15000).toISOString() }] } };
  };
  ctx.document = Object.assign(new EventTarget(), ctx.document, { hidden: false });
  const reply = await turn.recoverReply("Hello", new AbortController().signal);
  assert.equal(reply.message_id, "reply");
  assert.equal(reply.reply, "Answer");
});
