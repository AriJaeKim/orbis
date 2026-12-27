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
