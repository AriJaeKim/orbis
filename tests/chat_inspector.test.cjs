const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { readFileSync } = require("node:fs");
const { createRequire } = require("node:module");
const { JSDOM } = createRequire(require.resolve("../desktop/package.json"))("jsdom");
const html = require("./support/web_page.cjs").dashboardPage();
function section(start, end) {
  const i = html.indexOf(start), j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return html.slice(i, j);
}

function page(t, markup) {
  const { window } = new JSDOM(markup, { url: "https://example.test", runScripts: "outside-only" });
  t.after(() => window.close());
  window.eval(readFileSync(__dirname + "/../web/assets/host_labels.js", "utf8"));
  return window;
}

test("Back skips the real main overlay and closes only the menu above it", t => {
  const window = page(t, '<dialog id="orchPageOverlay"></dialog><dialog id="menu"></dialog>');
  const { document, HTMLDialogElement, history } = window;
  HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  HTMLDialogElement.prototype.close = function () { this.open = false; };
  const code = section("let menuHistoryDepth =", "function statusTone(");
  assert.doesNotMatch(code, /orchPageDialog/);
  assert.match(html, /<dialog id="orchPageOverlay"/);
  window.eval("const dlg = { open: false };" + code);
  const main = document.getElementById("orchPageOverlay"), menu = document.getElementById("menu");
  main.showModal();
  assert.equal(history.length, 1);
  menu.showModal();
  assert.equal(history.length, 2);
  assert.equal(window.__fwHandleMenuBack(), true);
  assert.equal(menu.open, false);
  assert.equal(window.__fwHandleMenuBack(), false);
  assert.equal(main.open, true);
});

test("the rail groups computers after pinning and nesting and preserves local T3 placement on refresh", t => {
  const window = page(t, '<div id="list"></div>');
  const { document } = window;
  const listEl = document.getElementById("list");
  const remote = 'PC <img src=x> "B"';
  const allThreads = [
    { id: "local", title: "Local", host_name: "PC A" },
    { id: "pinned", title: "Pinned", host_name: remote, pinned: true },
    { id: "remote", title: "Remote", host_name: remote },
    { id: "child", title: "Child", parent_thread_id: "local", host_name: remote }
  ];
  const opened = [];
  window.fwHost.learn(allThreads);
  window.eval(readFileSync(__dirname + "/../web/assets/thread_transcript.js", "utf8"));
  const ctx = vm.createContext({
    window, document, listEl, allThreads, activeFilter: "all", activeThreadId: "remote",
    archivedThreads: [], allSchedules: [], allDelegates: [], t3Page: [{ id: "t", title: "Bridge" }],
    searchInput: { value: "" }, pendingThreadPress: null, renderedThreads: new Map(),
    collectRunningIdSet: () => new Set(), collectSubagentEntries: () => [], mergeSubagents: () => [],
    isRunningStatus: () => false, isFailedStatus: () => false, isMainConsoleThread: () => false,
    isScheduledThreadRecord: () => false, normStatus: () => "completed", formatThreadSource: () => "orbis",
    bareSubagentId: String, firstScheduledTimestampMs: () => 1, loadThread: id => opened.push(id),
    THREAD_LIST_LIMIT: 50, MAIN_CONSOLE_ID: "main-console",
  });
  vm.runInContext(section("  function esc(s) {", "  function setDrawerOpen(open) {") +
    section("function t3Button(", "function t3Render()") +
    section("let lastThreadMarkup =", "function openScheduleAsThread"), ctx);
  ctx.renderThreadList(allThreads, false);
  assert.deepEqual([...listEl.querySelectorAll("[data-chat-computer]")].map(h => h.textContent), ["PC A", remote]);
  assert.equal(listEl.querySelector("img"), null);
  const rows = () => [...listEl.querySelectorAll("[data-chat-tid]")].map(row => row.dataset.chatTid);
  assert.deepEqual(rows(), ["subs-console", "t3:t", "local", "child", "pinned", "remote"]);
  const selected = listEl.querySelector(".is-active");
  ctx.renderThreadList(allThreads, false);
  assert.equal(listEl.querySelector(".is-active"), selected);
  selected.click();
  assert.deepEqual(opened, ["remote"]);
  listEl.querySelector("[data-chat-toggle-children]").click();
  assert.deepEqual(rows(), ["subs-console", "t3:t", "local", "pinned", "remote"]);
});

test("chat inspector opens once without retargeting a queued follow-up, draft, upload or Stop", () => {
  const m = require("./steer_queue_fixture.cjs").nativeQueue();
  m.setDraft("queued");
  m.submit();
  const queued = m.storedRaw();
  assert.equal(m.storedItems().length, 1);
  m.setDraft("unfinished");
  const file = { id: "u1", name: "diagram.png", mime: "image/png" };
  m.setAttachments([file]);
  m.setUploading(1);
  let opens = 0, reads = 0;
  m.ctx.dlg = { open: false, showModal() { this.open = true; opens++; } };
  m.ctx.loadThreads = () => { reads++; };
  vm.runInContext(section("window.fwOpenThreadOutput = function", "let inspectorVersion;") +
    section("  function openInspector() {", "  if (inspBtn)"), m.ctx);
  m.ctx.openInspector();
  assert.equal(opens, 1);
  assert.equal(reads, 1);
  assert.equal(m.win.__fwActiveChatThreadId, "t1");
  assert.equal(m.storedRaw(), queued);
  assert.equal(m.draft.value, "unfinished");
  assert.equal(m.state.attachments[0], file);
  assert.equal(m.state.attachmentUploads, 1);
  assert.equal(m.stopInlineBtn.hidden, false);
  assert.equal(m.calls.dispatches.length, 0);
});

test("failed, missing and rejected chat navigation leave the inspector and composer intact", async t => {
  const window = page(t, '<div id="body"></div><div id="orchStream">previous</div>');
  const document = window.document, body = document.getElementById("body");
  const dlg = { open: true, close() { this.open = false; } };
  const context = vm.createContext({ window, document, body, dlg });
  vm.runInContext(section("async function openThreadInFullChat(th)", "async function loadDetail("), context);
  for (const load of [undefined, async () => false, async () => { throw Error(); }]) {
    window.__fwLoadChatThread = load;
    assert.equal(await context.openThreadInFullChat({ thread_id: "remote" }), false);
    assert.equal(dlg.open, true);
    assert.match(body.querySelector('[role="alert"]').textContent, /Could not open/);
    assert.equal(document.getElementById("orchStream").textContent, "previous");
  }
});

test("renderThreadList uses a lazy O(1) schedule Set with <=500 visits and <=1000 lookups on 1000x500", t => {
  const window = page(t, '<div id="list"></div>');
  const { document } = window;
  const listEl = document.getElementById("list");
  const schedulesRaw = Array.from({ length: 500 }, (_, i) => ({ id: "sched-" + i, name: "Sched " + i }));
  schedulesRaw[42] = { id: "42", name: "String 42" };
  let scheduleVisits = 0;
  const allSchedules = new Proxy(schedulesRaw, {
    get(target, prop, receiver) {
      if (typeof prop === "string" && /^\d+$/.test(prop)) scheduleVisits += 1;
      return Reflect.get(target, prop, receiver);
    },
  });
  let setConstructs = 0;
  let setHasCalls = 0;
  class CountingSet extends Set {
    constructor(init) {
      super(init);
      if (init === undefined) setConstructs += 1;
    }
    has(v) {
      setHasCalls += 1;
      return super.has(v);
    }
  }
  const renderCode = section("  function esc(s) {", "  function setDrawerOpen(open) {") +
    section("let lastThreadMarkup =", "function renderScheduleHistory(");

  const makeCtx = (threads) => {
    const ctx = vm.createContext({
      window, document, listEl, allThreads: threads, activeFilter: "all", activeThreadId: "",
      archivedThreads: [], allSchedules, allDelegates: [], t3Page: [],
      searchInput: { value: "" }, pendingThreadPress: null, renderedThreads: new Map(),
      collectRunningIdSet: () => new Set(), collectSubagentEntries: () => [], mergeSubagents: () => [],
      isRunningStatus: () => false, isFailedStatus: () => false, isMainConsoleThread: () => false,
      isScheduledThreadRecord: () => false, normStatus: () => "completed", formatThreadSource: () => "orbis",
      bareSubagentId: String, firstScheduledTimestampMs: () => 1, loadThread: () => {},
      t3Recent: () => {}, Set: CountingSet,
      THREAD_LIST_LIMIT: 1200, THREAD_LIST_MAX: 1200, MAIN_CONSOLE_ID: "main-console",
      isDockedOrch: false, orchStream: null, streamEl: document.createElement("div"),
      titleEl: document.createElement("div"), orchTitleEl: null, srcTagEl: document.createElement("div"),
      setActiveChatThread: () => {}, scheduleActivity: () => null, reattachWorkingTurn: () => {},
      scheduleRunChanged: () => false, syncRemoteWork: () => {}, fetchChatList: async () => null,
      renderScheduleHistory: () => {},
    });
    vm.runInContext(renderCode, ctx);
    return ctx;
  };

  // 0 linked rows => 0 schedule Set builds and 0 schedule visits.
  const unlinked = [
    { id: "u1", title: "Plain", pinned: true },
    { id: "u2", title: "Prebound", schedule_id: "sched-1", _scheduleObj: { id: "sched-1" }, pinned: true },
    { id: "u3", title: "Falsy empty", schedule_id: "", pinned: true },
    { id: "u4", title: "Falsy zero", schedule_id: 0, pinned: true },
    { id: "u5", title: "T3 override", schedule_id: "sched-2", _t3Task: true, pinned: true },
  ];
  const ctx0 = makeCtx(unlinked);
  scheduleVisits = 0;
  setConstructs = 0;
  setHasCalls = 0;
  ctx0.renderThreadList(unlinked, false);
  assert.equal(setConstructs, 0, "must not build schedule Set when 0 linked rows");
  assert.equal(scheduleVisits, 0, "must not visit allSchedules when 0 linked rows");
  assert.equal(listEl.querySelector('[data-chat-tid="u2"]').getAttribute("data-run-schedule"), "sched-1");
  assert.equal(listEl.querySelector('[data-chat-tid="u3"]').hasAttribute("data-run-schedule"), false);
  assert.equal(listEl.querySelector('[data-chat-tid="u4"]').hasAttribute("data-run-schedule"), false);
  assert.equal(listEl.querySelector('[data-chat-tid="u5"]').getAttribute("data-t3-task"), "1");
  assert.equal(listEl.querySelector('[data-chat-tid="u5"]').hasAttribute("data-run-schedule"), false);

  // 1,000 linked rows x 500 schedules => <=500 schedule visits, 1 Set build, <=1,000 Set lookups, strict string/number identity.
  const linked = Array.from({ length: 1000 }, (_, i) => ({
    id: "t-" + i,
    title: "Thread " + i,
    pinned: true,
    schedule_id: i === 0 ? 42 : i === 1 ? "42" : "sched-" + (i % 500),
  }));
  const ctx1 = makeCtx(linked);
  scheduleVisits = 0;
  setConstructs = 0;
  setHasCalls = 0;
  ctx1.renderThreadList(linked, false);
  assert.equal(setConstructs, 1);
  assert.ok(scheduleVisits <= 500, `expected <=500 schedule visits, got ${scheduleVisits}`);
  assert.ok(setHasCalls <= 1000, `expected <=1000 Set lookups, got ${setHasCalls}`);
  assert.equal(listEl.querySelector('[data-chat-tid="t-0"]').hasAttribute("data-run-schedule"), false, "number 42 must not match string '42'");
  assert.equal(listEl.querySelector('[data-chat-tid="t-1"]').getAttribute("data-run-schedule"), "42", "string '42' must match string '42'");
  assert.equal(listEl.querySelector('[data-chat-tid="t-2"]').getAttribute("data-run-schedule"), "sched-2");

  // openScheduleAsThread fallback still finds schedule by id in allSchedules.
  ctx1.openScheduleAsThread("sched-7");
  assert.equal(ctx1.titleEl.textContent, "Sched 7");
});
