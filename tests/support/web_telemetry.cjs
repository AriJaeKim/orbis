"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { JSDOM } = require("node:module").createRequire(require.resolve("../../desktop/package.json"))("jsdom");
const page = require("./web_page.cjs").dashboardPage();
const tick = () => new Promise(resolve => setImmediate(resolve));
const response = (data, status = 200) => ({ ok: status === 200, status, json: async () => data });

function section(start, end) {
  const i = page.indexOf(start), j = page.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return page.slice(i, j);
}

function fixture(t, html) {
  const dom = new JSDOM(html, { url: "https://orbis.test", runScripts: "outside-only" });
  t.after(() => dom.window.close());
  const win = dom.window;
  const run = (source, file = "index.html") => vm.runInContext(source, dom.getInternalVMContext(), {
    filename: path.resolve(__dirname, "../../web", file),
    importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER
  });
  return { win, run };
}

const worker = state => ({ id: "worker", parent_thread_id: "parent", state });

async function streamFixture(t) {
  const { win, run } = fixture(t, '<div id="chatsThreadError"></div><main><div class="fw-chat-subagent-card" data-subagent-id="worker"></div></main>');
  const listeners = {}, timers = new Set(), lists = [], cards = [], published = [];
  const pending = new Map();
  const ready = Promise.withResolvers();
  const key = "orbis.events.cursor.v1";
  win.sessionStorage.setItem(key, "a-1");
  for (const name of ["thread_transcript", "event_stream_cursor", "delegate_events"]) {
    run(fs.readFileSync(path.resolve(__dirname, "../../web/assets/" + name + ".js"), "utf8"));
  }
  const connect = win.fwDelegateEvents.connect;
  win.fwDelegateEvents.connect = opts => connect({
    ...opts, random: () => 1,
    setTimeout(fn, ms) { const timer = { fn, ms }; timers.add(timer); return timer; },
    clearTimeout(timer) { timers.delete(timer); },
    EventSource: class {
      constructor() { ready.resolve(); }
      addEventListener(name, handler) { listeners[name] = handler; }
      close() {}
    }
  });
  Object.assign(win, {
    AbortSignal, activeThreadId: "parent", allDelegates: [], delegatesLoadedOnce: false,
    activeFilter: "all", listEl: { hidden: true }, mainConsoleDefaultApplied: false,
    isDockedOrch: false, streamEl: win.document.querySelector("main"), currentT3: () => null,
    isInlineSubagent: d => d.state === "running",
    chatSubagentCard: d => win.fwThreadTranscript.subagentCard(d, d.state, "", () => {}),
    fwPanelReadsInvalidate(prefix) {
      for (const url of pending.keys()) if (url.startsWith(prefix)) pending.delete(url);
    },
    fwPanelRead(url) {
      if (pending.has(url)) return pending.get(url);
      const read = Promise.withResolvers();
      lists.push({ url, ...read });
      const result = read.promise.finally(() => { if (pending.get(url) === result) pending.delete(url); });
      pending.set(url, result);
      return result;
    },
    fetch(url) {
      const read = Promise.withResolvers();
      cards.push({ url, ...read });
      return read.promise;
    },
    __fwRefreshSidebarWorkers() { published.push(win.__fwAllDelegates[0]?.state); }
  });
  run(section("async function fwTimedRequest(", "const HTTP_UNAUTHORIZED =") +
    section("  function readHistory(signal,", "  function historyBar(") +
    section("  const THREAD_FETCH_TIMEOUT_MS =", "  function fetchThreads(force, reason)") +
    section("  const SUBAGENT_CLOCK_TICK_MS =", "  window.__fwCurrentT3 = currentT3;"));
  await ready.promise;
  t.after(() => win.__fwDelegateEventStream.close());
  function gap() {
    listeners.resnapshot_required({ data: JSON.stringify({ replay_truncated: true, current_cursor: "a-9" }) });
  }
  function fire(ms) {
    const timer = [...timers].find(timer => timer.ms === ms);
    assert.ok(timer, "expected timer at " + ms + "ms");
    timers.delete(timer);
    timer.fn();
  }
  return { win, run, gap, fire, lists, cards, published, timers, cursor: () => win.sessionStorage.getItem(key) };
}

async function historyFixture(t) {
  const client = await streamFixture(t);
  const { win, run } = client;
  const history = Promise.withResolvers(), requests = [];
  const get = win.fetch;
  Object.assign(win, {
    titleEl: null, orchTitleEl: null, srcTagEl: null, MAIN_CONSOLE_ID: "main-console", nativeT3: null,
    allThreads: [], allSchedules: [], localThreadsCache: new Map(),
    setDrawerOpen() {}, saveMainConsoleSnapshot() {}, renderThreadList() {}, reattachWorkingTurn() {},
    budgetConfirmedHistory() {}, isMainConsoleThread: () => false, openInspector() {},
    fwPickThreadMessages: rows => rows, fwSyncThreadCache: (cache, id, rows) => cache.set(id, rows),
    fwThreadMessageKind: role => role, bindT3WakeLinks() {}, t3WakeMarkup() {}, esc: s => s,
    __fwCreateChatEntry: (_, kind, label, text) => Object.assign(win.document.createElement("article"), { textContent: text }),
    fetch(url, init) {
      if (!url.startsWith("/v1/threads/")) return get(url, init);
      const read = requests.length ? Promise.withResolvers() : history;
      requests.push({ url, signal: init.signal, ...read });
      return read.promise;
    }
  });
  run(fs.readFileSync(path.resolve(__dirname, "../../web/assets/subthreads_tray.js"), "utf8") +
    require("../chat_thread_selection.cjs")(page) +
    section("function classifySubStatus(", "// Aliases bridge") +
    section("const historyId = m =>", "async function loadMainHistory(") +
    section("async function loadThread(", "// Only local turns own a trace") +
    section("function renderConversation(", "window.__fwLoadChatThread ="));
  const thread = { id: "parent" };
  const message = { id: "recent", role: "assistant", content: "Recent" };
  win.renderConversation("parent", thread, [message], [worker("running")]);
  const find = selector => win.streamEl.querySelector(selector);
  assert.equal(find(".fw-subthreads-running").textContent, "1 running");
  return { ...client, history, requests, thread, message, find };
}

async function switchingThread(t) {
  const client = await historyFixture(t);
  const { win, cards } = client;
  const loading = win.loadThread("next");
  const child = (id, state = "running") => ({ id, state, parent_thread_id: "next" });
  async function change(id, state) {
    win.__fwOnDelegateEvents([{ task_id: id }]);
    await tick();
    cards.at(-1).resolve(state ? response({ delegate: child(id, state) }) : response(null, 410));
    await tick();
  }
  return { ...client, loading, child, change };
}

async function returningToPagedThread(t, late) {
  const client = await historyFixture(t);
  const { win, requests, message, thread, find } = client;
  const page = Promise.withResolvers();
  const older = { agents: [{ ...worker("running"), id: "pre-gap" }], total: 2, running: 1 };
  win.renderConversation("parent", thread, [message], [worker("completed")], false, [], null,
    { total: 2, running: 1, next: "older", older: () => page.promise });
  find(".fw-subthreads-toggle").click();
  find(".fw-subthreads-more").click();
  if (!late) {
    page.resolve(older);
    await tick();
    assert.ok(find('[data-subagent-id="pre-gap"]'));
  }
  const leaving = win.loadThread("away");
  const returning = win.loadThread("parent");
  requests[0].resolve(response({ thread: { id: "away" }, messages: [message] }));
  await leaving;
  return { ...client, page, older, returning };
}

module.exports = { section, fixture, tick, response, worker, streamFixture, historyFixture, switchingThread, returningToPagedThread };
