const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const read = path => readFileSync(join(__dirname, "../web", path), "utf8");
const html = require("./support/web_page.cjs").dashboardPage();
function section(from, to) {
  const start = html.indexOf(from);
  const end = html.indexOf(to, start);
  assert.ok(start >= 0 && end > start, from);
  return html.slice(start, end);
}

const running = { id: "live", title: "Running job", status: "running" };
const done = { id: "done", title: "Finished job", status: "completed" };
const message = id => ({ id, role: "assistant", content: id });
const warning = ".fw-delegates-unavailable";
const inline = ".fw-chat-subagent-card";
const row = ".fw-subthreads-row";

function reveal(find) {
  const toggle = find(".fw-subthreads-toggle");
  assert.equal(toggle.getAttribute("aria-expanded"), "false");
  assert.equal(find(row), null, "collapsed history defers row creation");
  toggle.click();
  assert.equal(toggle.getAttribute("aria-expanded"), "true");
}

function client(t) {
  const dom = new JSDOM("<main></main>", { runScripts: "outside-only" });
  t.after(() => dom.window.close());
  const ctx = dom.getInternalVMContext();
  const stream = ctx.document.querySelector("main");
  const calls = [];
  let response;
  Object.assign(ctx, {
    streamEl: stream, isDockedOrch: false, titleEl: null, orchTitleEl: null, srcTagEl: null,
    MAIN_CONSOLE_ID: "main-console", activeThreadId: null, nativeT3: null,
    allThreads: [], allSchedules: [], localThreadsCache: new Map(),
    setDrawerOpen() {}, saveMainConsoleSnapshot() {}, renderThreadList() {}, reattachWorkingTurn() {},
    budgetConfirmedHistory() {}, isMainConsoleThread: () => false, openInspector() {},
    fwPickThreadMessages: msgs => msgs, fwSyncThreadCache: (cache, id, msgs) => cache.set(id, msgs),
    fwThreadMessageKind: role => role, bindT3WakeLinks() {}, t3WakeMarkup() {}, esc: s => s,
    __fwCreateChatEntry: (_, kind, label, text) => Object.assign(ctx.document.createElement("article"), { textContent: text }),
    async fetch(url) {
      calls.push(url);
      if (response instanceof Error) throw response;
      const body = response;
      return { ok: true, json: async () => body };
    },
  });
  vm.runInContext(read("assets/thread_transcript.js") + read("assets/subthreads_tray.js") +
    require("./chat_thread_selection.cjs")(html) +
    section("function classifySubStatus(", "// Aliases bridge") +
    section("const historyId = m =>", "async function loadMainHistory(") +
    section("async function loadThread(", "// Only local turns own a trace") +
    section("function renderConversation(", "window.__fwLoadChatThread ="), ctx);
  const load = (tid, data, opts) => {
    response = data instanceof Error ? data : { thread: { id: tid, messages: [message("latest")] }, ...data };
    return ctx.loadThread(tid, null, null, opts);
  };
  return { ctx, stream, calls, load, find: selector => stream.querySelector(selector) };
}

for (const field of ["delegates", "subagents"]) {
  test(field + " outage keeps same-thread rows until an authoritative empty result", async t => {
    const { load, stream, find } = client(t);
    await load("a", { [field]: [running, done] });
    const card = find(inline);
    assert.ok(card);
    await load("a", { [field + "_unavailable"]: true, messages: [message("newer")] });
    assert.equal(find("article").textContent, "newer");
    assert.equal(find(inline), card);
    reveal(find);
    assert.equal(stream.querySelectorAll(row).length, 2);
    assert.match(find(warning).textContent, /last known/);
    await load("a", { [field]: [] });
    assert.equal(find(warning), null);
    assert.equal(find(row), null);
    assert.equal(find(inline), null);
  });
}

test("an unavailable empty thread never inherits the previous thread's delegates", async t => {
  const { load, find, stream } = client(t);
  await load("a", { delegates: [running, done] });
  await load("b", { delegates_unavailable: true, messages: [] });
  assert.equal(find(warning).textContent, "Subthreads unavailable.");
  assert.equal(find(row), null);
  assert.equal(find(inline), null);
  await load("b", { delegates: [], messages: [] });
  assert.equal(find(warning), null);
  assert.match(stream.textContent, /No messages recorded/);
});

test("cursor omission preserves live updates and the outage notice without rebuilding delegates", async t => {
  const { ctx, stream, calls, load, find } = client(t);
  await load("a", { delegates: [running] });
  reveal(find);
  ctx.fwSubthreadsTray.upsert(stream, "a", done, ctx.subthreadTrayOptions(false));
  const first = find(row);
  const card = find(inline);
  assert.ok(first && card);
  const opts = { cursor: "prev", prependTo: [message("latest")] };
  await load("a", { messages: [message("older")] }, opts);
  assert.deepEqual(calls, [
    "/v1/threads/a?max_bytes=786432",
    "/v1/threads/a?max_bytes=786432&cursor=prev&include_delegates=0",
  ]);
  assert.deepEqual([...stream.querySelectorAll("article")].map(el => el.textContent), ["older", "latest"]);
  assert.equal(find(warning), null);
  assert.equal(find(row), first);
  assert.equal(find(inline), card);
  assert.equal(stream.querySelectorAll(row).length, 2);
  await load("a", { delegates_unavailable: true });
  await load("a", { messages: [message("older")] }, opts);
  assert.equal(find(row), first);
  assert.equal(find(inline), card);
  assert.match(find(warning).textContent, /last known/);
});

test("cursor omission preserves an outage even when no delegates have loaded", async t => {
  const { load, find } = client(t);
  await load("a", { delegates_unavailable: true });
  await load("a", { messages: [message("older")] }, { cursor: "prev", prependTo: [message("latest")] });
  assert.equal(find("article").textContent, "older");
  assert.equal(find(warning).textContent, "Subthreads unavailable.");
  assert.equal(find(row), null);
  assert.equal(find(inline), null);
});

test("cached transcript fallback keeps same-thread delegate status visibly stale", async t => {
  const { load, find } = client(t);
  await load("a", { delegates: [done] });
  await load("a", new Error("offline"));
  reveal(find);
  assert.equal(find(row).dataset.subagentId, "done");
  assert.match(find(warning).textContent, /last known/);
});

test("cursor pages with explicit delegate snapshots can recover from an outage", async t => {
  const { load, find } = client(t);
  await load("a", { delegates: [running] });
  const opts = { cursor: "prev", prependTo: [message("latest")] };
  await load("a", { messages: [message("older")], delegates_unavailable: true }, opts);
  assert.ok(find(inline));
  assert.match(find(warning).textContent, /last known/);
  await load("a", { messages: [message("oldest")], delegates: [] }, { ...opts, cursor: "first" });
  assert.equal(find(inline), null);
  assert.equal(find(row), null);
  assert.equal(find(warning), null);
});
