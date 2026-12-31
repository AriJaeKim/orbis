const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("./support/web_page.cjs").dashboardPage();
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

function harness(initial = {}) {
  let now = 10000;
  const stream = element();
  const window = {
    ...initial, __fwActiveChatThreadId: "a", __fwOrchRunningThreadId: "a",
    EventSource: class extends EventTarget {
      static CONNECTING = 0;
      static OPEN = 1;
      static CLOSED = 2;
      constructor() { super(); window.source = this; this.readyState = 1; }
      addEventListener(name, fn) { super.addEventListener(name, fn); this[name] = fn; }
      set onerror(fn) { super.addEventListener("error", fn); }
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
    fwReadThread: async () => ({ ok: false }), budgetConfirmedHistory() {},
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
    require("./chat_thread_rows.cjs")(html) + section("let nativeT3 =", "window.__fwLoadChatThread ="), ctx);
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

test("an initial EventSource transport error closes the stream and falls back to trace polling", async () => {
  const { ctx, window, store } = harness();
  await new Promise(setImmediate);
  const turn = window.__fwWorkingTurn;
  const status = turn.wrap.querySelector(".fw-work-meta").children.at(-1);
  window.source.readyState = window.EventSource.CONNECTING;
  window.source.dispatchEvent(new Event("error"));
  assert.equal(window.source.readyState, window.EventSource.CLOSED);
  assert.equal(turn.traceSource, null);
  assert.equal(status.textContent, "Trace: Polling fallback");
  assert.equal(store.getSnapshot().events.length, 0);
  ctx.fetch = async url => url === "/v1/prompt/trace?id=p&after=0"
    ? { ok: true, json: async () => ({ prompt_id: "p", found: true, next_index: 1,
        events: [{ kind: "status", title: "From polling" }] }) }
    : { ok: false };
  ctx.document.hidden = false;
  window.tick();
  await new Promise(setImmediate);
  assert.equal(store.getSnapshot().events[0].title, "From polling");
});

test("invalid trace data cannot suppress fallback on the first connection error", () => {
  const { window } = harness();
  const status = window.__fwWorkingTurn.wrap.querySelector(".fw-work-meta").children.at(-1);
  for (const data of ["{", "null", "42", '{"events":[42]}', '[{"kind":"status"},null]', '{"events":[[]]}', '{"events":false}']) {
    window.source.dispatchEvent(new MessageEvent("trace", { data }));
    assert.notEqual(status.textContent, "Trace: Live SSE");
  }
  window.source.readyState = window.EventSource.CONNECTING;
  window.source.dispatchEvent(new Event("error"));
  assert.equal(status.textContent, "Trace: Polling fallback");
});

test("empty trace batches allow initial fallback unless they signal completion", () => {
  for (const [type, data, done] of [
    ["trace", "[]", false], ["prompt_trace", '{"events":[]}', false],
    ["done", "[]", true], ["prompt_trace", '{"events":[],"done":true}', true]
  ]) {
    const { window } = harness();
    const turn = window.__fwWorkingTurn;
    window.source.dispatchEvent(new MessageEvent(type, { data }));
    if (!done) {
      window.source.readyState = window.EventSource.CONNECTING;
      window.source.dispatchEvent(new Event("error"));
      assert.equal(turn.wrap.querySelector(".fw-work-meta").children.at(-1).textContent, "Trace: Polling fallback");
    }
    assert.equal(window.source.readyState, window.EventSource.CLOSED);
    assert.equal(turn.traceSource, null);
  }
});

test("valid trace batches still deliver their events", () => {
  const { window, store } = harness();
  const events = [{ kind: "status", title: "Running" }, { kind: "tool_call", title: "Check" }];
  window.source.dispatchEvent(new MessageEvent("prompt_trace", { data: JSON.stringify({ events }) }));
  assert.deepEqual(Array.from(store.getSnapshot().events, row => row.title), ["Running", "Check"]);
});

test("a named SSE error with trace data remains an application event", () => {
  const { window, store } = harness();
  const turn = window.__fwWorkingTurn;
  window.source.dispatchEvent(new MessageEvent("error", { data: JSON.stringify({ title: "Task failed" }) }));
  assert.equal(store.getSnapshot().events[0].kind, "error");
  assert.equal(turn.traceSource, window.source);
  assert.equal(turn.wrap.querySelector(".fw-work-meta").children.at(-1).textContent, "Trace: Live SSE");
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
  turn.priorMessageCount = 0;
  const reply = await turn.recoverReply("Hello", new AbortController().signal);
  assert.equal(reply.message_id, "reply");
  assert.equal(reply.reply, "Answer");
});

function completedCopy(ctx, snapshot) {
  const copy = {};
  ctx.createEngCopyButton = (_, label, read) => { copy[label] = read; return element(); };
  vm.runInContext(section("function fwApplyRouteToTelemetryLines(", "function getLiveRoutingTelemetry(") +
    section("function createReplyActivityDetails(", "function syncOrchWorkingBubble("), ctx);
  ctx.createReplyActivityDetails(snapshot);
  return copy["Copy full execution trace, thinking, and tool calls"]();
}

test("turn ownership precedes display limits and completion leaves background work active", async () => {
  const foreign = Array.from({ length: 5 }, () => ({ parent_thread_id: "b", title: "Other", pr: 9, status: "running" }));
  const { ctx, window } = harness({
    __fwOrchSubagents: { subs: [...foreign, { status: "running" }, { title: "Mine", parent_thread_id: "a", status: "running" }] },
    __fwLiveSnapshot: { gate_queue: { running: [...foreign, { pr: 8 }, { parent_thread_id: "a", pr: 7 }] } }
  });
  await new Promise(setImmediate);
  const snap = window.__fwWorkingTurn.snapshot;
  assert.deepEqual(Array.from(snap.tasks, t => t.label), [
    "Prompt intake & routing", "Model execution (Awaiting route)", "Subagent: Mine", "CORE Gate PR #7"
  ]);
  const text = completedCopy(ctx, snap);
  assert.match(text, /\[active\] Subagent: Mine/);
  assert.match(text, /\[active\] CORE Gate PR #7/);
  assert.match(text, /\[done\] Model execution \(Awaiting route\)\n/);
  assert.doesNotMatch(text, /\[done\].*running|Other/);
});

test("RAG outcome survives completion and is visible in badges and copied text", () => {
  const { ctx, window, emit } = harness();
  emit(1, { kind: "rag", status: "ok", rag_status: "timeout" });
  emit(2, { kind: "rag", status: "ok", detail: "reason=offline status=unavailable engine=hybrid" });
  emit(3, { kind: "rag", status: "error" });
  emit(4, { kind: "done", status: "ok" });
  const snap = window.__fwWorkingTurn.snapshot;
  assert.deepEqual(Array.from(snap.traceEvents, e => e.status), ["timeout", "warn", "warn", "ok"]);
  const text = completedCopy(ctx, snap);
  assert.match(text, /\[rag \| timeout\]/);
  assert.match(text, /\[rag \| warn\]/);
  assert.doesNotMatch(text, /\[rag \| ok\]/);
  vm.runInContext(section("function getTraceIconMeta(", "const TRACE_COPY_FEEDBACK_MS"), ctx);
  const badge = {};
  ctx.updateTraceRowElement({ dataset: {}, classList: { toggle() {} },
    querySelector: s => s === ".fw-trace-badge" ? badge : null }, snap.traceEvents[0]);
  assert.equal(badge.hidden, false);
  assert.equal(badge.textContent, "timeout");
});

test("completed responses stay separate and SSE close adds no second Done", () => {
  const { ctx, window, emit, store } = harness();
  for (const [i, detail] of ["interim", "final"].entries())
    emit(i + 1, { kind: "delta", title: "Response", detail, status: "ok" });
  emit(3, { kind: "done", title: "Done", detail: "final", status: "ok" });
  window.source.done({ type: "done", data: '{"done":true}' });
  const text = completedCopy(ctx, window.__fwWorkingTurn.snapshot);
  assert.equal(text.match(/\[done \| ok\]/g)?.length, 1);
  assert.equal(text.match(/final/g)?.length, 1);
  assert.doesNotMatch(text, /interimfinal/);
  assert.deepEqual(Array.from(store.getSnapshot().events, e => e.kind), ["delta", "delta", "done"]);
});

test("command previews do not echo and only a quiet rg exit 1 means no matches", () => {
  const { window, emit } = harness();
  const cmd = 'pwsh.exe -Command "rg missing file"';
  emit(1, { kind: "tool_call", title: ">_ pwsh.exe -Command...", detail: cmd });
  const result = { kind: "tool_result", status: "error", title: ">_ " + cmd + " (exit 1)", detail: cmd };
  emit(2, result);
  emit(3, { ...result, stderr: "permission denied" });
  emit(4, { ...result, detail: "file not found" });
  emit(5, { ...result, title: ">_ rg x (exit 2)", detail: "rg x" });
  emit(6, { ...result, title: ">_ git status (exit 1)", detail: "git status" });
  const rows = window.__fwWorkingTurn.snapshot.traceEvents;
  assert.equal(rows[0].title, "Command");
  assert.equal(rows[0].detail, cmd + "\nNo matches");
  assert.deepEqual(Array.from(rows, e => e.status), ["info", "error", "error", "error", "error"]);
});

test("rg exit 1 preserves diagnostics prefixed by the command", () => {
  const { window, emit } = harness();
  const detail = "rg x: permission denied";
  emit(1, { kind: "tool_result", status: "error", title: ">_ rg x (exit 1)", detail });
  const [row] = window.__fwWorkingTurn.snapshot.traceEvents;
  assert.equal(row.detail, detail);
  assert.equal(row.status, "error");
});

test("equivalent terminal events with distinct sequence numbers render once per turn", () => {
  const { window, emit } = harness();
  const done = { kind: "done", title: "Done", detail: "Finished tests", status: "ok" };
  emit(1, done);
  emit(2, { ...done });
  assert.deepEqual(Array.from(window.__fwWorkingTurn.snapshot.traceEvents, e => e.detail), ["Finished tests"]);
});

test("live Gemini steps settle, suppress empty planning and update the execution task", () => {
  const { window, emit, store } = harness();
  const snap = window.__fwWorkingTurn.snapshot;
  const task = { label: "Model execution (Gemini)", detail: "Routing", status: "active" };
  snap.tasks.push(task);
  emit(1, { kind: "status", title: "Running gemini CLI" });
  emit(2, { kind: "status", title: "Session \u00b7 gemini-4-neon" });
  for (const seq of [3, 4]) emit(seq, { kind: "thinking", detail: "Planning next step" });
  emit(5, { kind: "thinking", detail: "Checking files" });
  assert.equal(task.detail, "Thinking");
  emit(6, { kind: "tool_call", title: ">_ git status", detail: "git status" });
  assert.equal(task.detail, "Running tool");
  assert.deepEqual(Array.from(store.getSnapshot().events, e => e.status), ["done", "done", "done", "running"]);
  emit(7, { kind: "tool_result", title: "run_command", detail: "0.77s", stdout: "clean\n" + "x".repeat(200) });
  const rows = snap.traceEvents;
  assert.deepEqual(Array.from(rows, e => e.status), ["ok", "ok", "ok", "ok"]);
  assert.match(rows[3].preview, /^0\.77s clean/);
  assert.equal(rows[3].preview.length, 120);
  assert.equal(rows[3].detail, "git status\n0.77s\nclean\n" + "x".repeat(200));
  emit(8, { kind: "delta", detail: "Ready" });
  assert.equal(task.detail, "Responding");
});

test("parallel Gemini results preserve command identity and failures", () => {
  const { window, emit } = harness();
  for (const id of [1, 2]) emit(id, { kind: "tool_call", tool_call_id: "agy-step-" + id,
    title: ">_ cmd" + id, detail: "cmd" + id });
  emit(3, { kind: "tool_result", tool_call_id: "agy-step-2", status: "error", detail: "0.20s\nfailed" });
  const snap = window.__fwWorkingTurn.snapshot;
  assert.equal(snap.phase, "Running tool");
  emit(4, { kind: "tool_result", tool_call_id: "agy-step-1", detail: "0.45s" });
  assert.deepEqual(Array.from(snap.traceEvents, e => [e.status, e.detail]),
    [["ok", "cmd1\n0.45s"], ["error", "cmd2\n0.20s\nfailed"]]);
});

function traceViews(h) {
  return [h.window.__fwWorkingTurn.snapshot.traceEvents, h.store.getSnapshot().events];
}

test("Codex reverse completions match the original command before display normalization", () => {
  const h = harness();
  for (const [i, cmd] of ["git status", "git diff"].entries())
    h.emit(i + 1, { kind: "tool_call", title: ">_ " + cmd, detail: cmd, status: "running" });
  h.emit(3, { kind: "tool_result", title: ">_ git diff (exit 2)", detail: "bad option", status: "error" });
  h.emit(4, { kind: "tool_result", title: ">_ git status", detail: "git status", status: "ok" });
  for (const [i, rows] of traceViews(h).entries())
    assert.deepEqual(Array.from(rows, e => [e.status, e.detail]),
      [[i ? "done" : "ok", "git status"], ["error", "git diff\nbad option"]]);
});

test("fallback retires unfinished calls and isolates anonymous results and reused step IDs", () => {
  const h = harness();
  h.emit(1, { kind: "status", title: "Running codex CLI", execution: { provider: "codex" } });
  h.emit(2, { kind: "tool_call", title: "Read", detail: "old", tool_call_id: "step-1" });
  h.emit(3, { kind: "status", title: "Fallback to agy" });
  h.emit(4, { kind: "status", title: "Running agy CLI", execution: { provider: "agy" } });
  h.emit(5, { kind: "tool_result", title: "Tool error", detail: "unrelated", status: "error" });
  h.emit(6, { kind: "tool_call", title: "Read", detail: "new", tool_call_id: "step-1" });
  h.emit(7, { kind: "tool_result", title: "Read", detail: "output", tool_call_id: "step-1" });
  for (const [i, rows] of traceViews(h).entries())
    assert.deepEqual(Array.from(rows.filter(e => e.kind.startsWith("tool_")), e => [e.kind, e.status, e.detail]),
      [["tool_call", "unknown", "old"], ["tool_result", "error", "unrelated"], ["tool_call", i ? "done" : "ok", "new\noutput"]]);
});

test("sequential anonymous calls with repeated labels keep separate outputs", () => {
  const h = harness();
  for (const [i, cmd] of ["first", "second"].entries()) {
    h.emit(i * 2 + 1, { kind: "tool_call", title: "Read", detail: cmd });
    h.emit(i * 2 + 2, { kind: "tool_result", title: "Tool result", detail: String(i) });
  }
  for (const rows of traceViews(h))
    assert.deepEqual(Array.from(rows, e => e.detail), ["first\n0", "second\n1"]);
});

test("equal active labels and generic results stay separate, preserving both call IDs", () => {
  const h = harness();
  for (const id of ["a", "b"]) h.emit(id === "a" ? 1 : 2, { kind: "tool_call", title: "Read", detail: id, call_id: id });
  h.emit(3, { kind: "tool_result", title: "Read", detail: "unknown owner", status: "error" });
  h.emit(4, { kind: "tool_result", title: "Tool result", detail: "unidentified" });
  for (const rows of traceViews(h))
    assert.deepEqual(Array.from(rows, e => [e.kind, e.id, e.detail]),
      [["tool_call", "a", "a"], ["tool_call", "b", "b"], ["tool_result", "", "unknown owner"], ["tool_result", "", "unidentified"]]);
});

test("direct provider trace respects retry markers, explicit provider changes and contradictory commands", () => {
  const { store } = harness();
  const call = { kind: "tool_call", title: ">_ a", status: "running", detail: "a", provider: "codex" };
  const result = { kind: "tool_result", title: ">_ b (exit 1)", status: "error", detail: "b failed" };
  store.ingestEvent(call);
  store.ingestEvent(result);
  store.ingestEvent({ kind: "status", title: "Retrying via loopback", status: "running" });
  store.ingestEvent({ ...call, call_id: "one" });
  store.ingestEvent({ ...result, call_id: "one", provider: "agy" });
  assert.deepEqual(Array.from(store.getSnapshot().events.filter(e => e.kind.startsWith("tool_")), e => [e.status, e.detail]),
    [["unknown", "a"], ["error", "b failed"], ["unknown", "a"], ["error", "b failed"]]);
});

test("eviction from the provider timeline cannot make an ambiguous result look unique", () => {
  const h = harness();
  h.emit(1, { kind: "tool_call", title: ">_ same", detail: "same\nfirst" });
  for (let i = 2; i <= 121; i++) h.emit(i, { kind: "status", title: "Step " + i, status: "ok" });
  h.emit(122, { kind: "tool_call", title: ">_ same", detail: "same\nsecond" });
  h.emit(123, { kind: "tool_result", title: ">_ same (exit 1)", status: "error", detail: "failed" });
  h.emit(124, { kind: "done", title: "Done" });
  for (const rows of traceViews(h)) {
    const calls = rows.filter(e => e.kind === "tool_call");
    assert.equal(calls.at(-1).detail, "same\nsecond");
    assert.ok(calls.every(e => e.status === "unknown"));
    assert.equal(rows.find(e => e.kind === "tool_result").detail, "failed");
  }
});

test("explicit IDs disambiguate equal command previews even after an anonymous result", () => {
  const h = harness();
  for (const id of [1, 2]) h.emit(id, { kind: "tool_call", title: ">_ a", detail: "a", call_id: String(id) });
  h.emit(3, { kind: "tool_result", title: ">_ a", detail: "unattributed" });
  h.emit(4, { kind: "tool_result", call_id: "2", title: "Tool error", status: "error", detail: "failed" });
  h.store.finishPrompt({ promptId: "p", ok: true });
  assert.deepEqual(Array.from(h.store.getSnapshot().events, e => [e.status, e.detail]),
    [["unknown", "a"], ["error", "a\nfailed"], ["ok", "unattributed"]]);
});

test("Done does not repeat joined responses after an intervening status", () => {
  const { window, emit } = harness();
  emit(1, { kind: "delta", title: "Response", detail: "first", status: "ok" });
  emit(2, { kind: "delta", title: "Response", detail: "last", status: "ok" });
  emit(3, { kind: "status", title: "Steer accepted", detail: "steer_1", status: "ok" });
  emit(4, { kind: "done", title: "Done", detail: "first\nlast", status: "ok" });
  assert.ok(window.__fwWorkingTurn.acceptedSteers.has("steer_1"));
  assert.equal(window.__fwWorkingTurn.snapshot.traceEvents.at(-1).detail, "");
});
