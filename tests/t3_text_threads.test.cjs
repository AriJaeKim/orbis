const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { createRequire } = require("node:module");
const { JSDOM } = createRequire(require.resolve("../desktop/package.json"))("jsdom");

const ROOT = join(__dirname, "..");
const t3 = require("../web/assets/t3_text_threads.js");
const html = require("./support/web_page.cjs").dashboardPage();

test("density parses to text by default and flips between text and cards", () => {
  assert.equal(t3.DEFAULT_DENSITY, "text");
  assert.equal(t3.parseDensity(null), "text");
  assert.equal(t3.parseDensity("bogus"), "text");
  assert.equal(t3.parseDensity("cards"), "cards");
  assert.equal(t3.otherDensity("text"), "cards");
  assert.equal(t3.otherDensity("cards"), "text");
  assert.equal(t3.loadDensity({ getItem: () => { throw new Error("blocked"); } }), "text");
});

test("formatRelativeAge buckets seconds, minutes, hours, days and rejects bad input", () => {
  const now = 10_000_000_000;
  assert.equal(t3.formatRelativeAge(now, now - 12_000), "12s");
  assert.equal(t3.formatRelativeAge(now, now - 5 * 60_000), "5m");
  assert.equal(t3.formatRelativeAge(now, now - 3 * 3_600_000), "3h");
  assert.equal(t3.formatRelativeAge(now, now - 2 * 86_400_000), "2d");
  assert.equal(t3.formatRelativeAge(now, now + 60_000), "");
  assert.equal(t3.formatRelativeAge(now, NaN), "");
  assert.equal(t3.formatRelativeAge(now, 0), "");
});

test("parseTimestampMs accepts epoch seconds, epoch ms and ISO strings", () => {
  assert.equal(t3.parseTimestampMs("1700000000"), 1_700_000_000_000);
  assert.equal(t3.parseTimestampMs(1_700_000_000_000), 1_700_000_000_000);
  assert.equal(t3.parseTimestampMs("2026-12-16T00:00:00Z"), Date.parse("2026-12-16T00:00:00Z"));
  assert.ok(Number.isNaN(t3.parseTimestampMs("")));
  assert.ok(Number.isNaN(t3.parseTimestampMs(null)));
  assert.ok(Number.isNaN(t3.parseTimestampMs("not a date")));
});

test("parseSeen drops invalid entries and pruneSeen keeps the newest", () => {
  assert.deepEqual(t3.parseSeen("{bad json"), {});
  assert.deepEqual(t3.parseSeen("[1,2]"), {});
  assert.deepEqual(t3.parseSeen(JSON.stringify({ a: 5, b: "x", c: -1, ["k".repeat(300)]: 9 })), { a: 5 });
  assert.deepEqual(t3.pruneSeen({ a: 1, b: 3, c: 2 }, 2), { b: 3, c: 2 });
  const small = { a: 1 };
  assert.equal(t3.pruneSeen(small, 2), small);
});

test("isUnread compares updated time to last seen or the baseline and skips the open thread", () => {
  const seen = { t1: 100 };
  assert.equal(t3.isUnread(seen, "t1", 150, null, 0), true);
  assert.equal(t3.isUnread(seen, "t1", 90, null, 0), false);
  assert.equal(t3.isUnread(seen, "t1", 150, "t1", 0), false);
  assert.equal(t3.isUnread(seen, "t2", 150, null, 200), false, "older than first-run baseline");
  assert.equal(t3.isUnread(seen, "t2", 250, null, 200), true);
  assert.equal(t3.isUnread(seen, "t2", NaN, null, 200), false);
  assert.equal(t3.isUnread(seen, "", 250, null, 200), false);
});

test("nextFocusIndex handles arrows, j/k, Home/End and clamps", () => {
  assert.equal(t3.nextFocusIndex(0, 0, "ArrowDown"), null);
  assert.equal(t3.nextFocusIndex(3, -1, "ArrowDown"), 0);
  assert.equal(t3.nextFocusIndex(3, -1, "k"), 2);
  assert.equal(t3.nextFocusIndex(3, 2, "j"), 2);
  assert.equal(t3.nextFocusIndex(3, 0, "ArrowUp"), 0);
  assert.equal(t3.nextFocusIndex(3, 1, "Home"), 0);
  assert.equal(t3.nextFocusIndex(3, 1, "End"), 2);
  assert.equal(t3.nextFocusIndex(3, 1, "x"), null);
});

function makeDom({ storage = {}, now = Date.now() } = {}) {
  const iso = (ms) => new Date(ms).toISOString();
  const dom = new JSDOM(`<!doctype html><body>
    <div class="fw-chats-sb-head"><div><button id="chatsNewThreadBtn">+</button></div></div>
    <input id="chatsRagSearchInput">
    <div id="chatsThreadList">
      <button data-chat-tid="a" class="is-active" data-chat-updated="${iso(now - 5_000)}"><div class="fw-chats-thread-row1"><span>A</span></div></button>
      <button data-chat-tid="b" data-chat-updated="${iso(now - 120_000)}"><div class="fw-chats-thread-row1"><span>B</span></div></button>
      <button data-chat-tid="c" data-chat-updated=""><div class="fw-chats-thread-row1"><span>C</span></div></button>
    </div></body>`, { url: "https://example.invalid/" });
  for (const [k, v] of Object.entries(storage)) dom.window.localStorage.setItem(k, v);
  Object.defineProperty(dom.window.document, "hidden", { value: false, configurable: true });
  return dom;
}

test("controller mounts the toggle, applies body density, decorates rows and persists the switch", () => {
  const now = Date.now();
  const dom = makeDom({ now, storage: { [t3.SEEN_KEY + ".baseline"]: String(now - 3_600_000) } });
  const { document, localStorage } = dom.window;
  const ctl = t3.createController(document, dom.window);
  ctl.init();

  assert.ok(document.body.classList.contains("fw-thread-density-text"));
  const toggle = document.getElementById("chatsDensityToggleBtn");
  assert.ok(toggle, "toggle mounted");
  assert.equal(toggle.nextElementSibling.id, "chatsNewThreadBtn");
  assert.equal(toggle.textContent, "Cards");

  const rowB = document.querySelector('[data-chat-tid="b"]');
  assert.equal(document.querySelector('[aria-current="true"]').dataset.chatTid, "a");
  assert.equal(rowB.hasAttribute("aria-current"), false);
  assert.ok(rowB.classList.contains("is-unread"), "updated after baseline, not open");
  assert.ok(rowB.querySelector(".fw-t3-row-unread"));
  assert.equal(rowB.querySelector(".fw-t3-row-age").textContent, "2m");
  const rowA = document.querySelector('[data-chat-tid="a"]');
  assert.equal(rowA.classList.contains("is-unread"), true, "unconfirmed active thread stays unread");
  assert.equal(ctl.seen.a, undefined, "init/redraw never marks active thread seen");
  const rowC = document.querySelector('[data-chat-tid="c"]');
  assert.equal(rowC.querySelector(".fw-t3-row-age"), null, "no timestamp, no age");

  rowB.dispatchEvent(new dom.window.MouseEvent("click", { bubbles: true }));
  assert.equal(rowB.classList.contains("is-unread"), true, "click alone does not clear unread");
  assert.equal(localStorage.getItem(t3.SEEN_KEY), null, "click alone does not persist seen");

  const rowBUpdated = document.querySelector('[data-chat-tid="b"]').getAttribute("data-chat-updated");
  assert.equal(ctl.confirmSeen("b", rowBUpdated), true);
  assert.equal(rowB.classList.contains("is-unread"), false, "confirmed transcript clears unread");
  assert.equal(JSON.parse(localStorage.getItem(t3.SEEN_KEY)).b, Date.parse(rowBUpdated));

  toggle.click();
  assert.equal(ctl.density, "cards");
  assert.equal(localStorage.getItem(t3.DENSITY_KEY), "cards");
  assert.ok(document.body.classList.contains("fw-thread-density-cards"));
  assert.equal(document.body.classList.contains("fw-thread-density-text"), false);
  dom.window.close();
});

test("controller keyboard: arrows move focus between rows, modifiers ignored, '/' focuses search", () => {
  const dom = makeDom();
  const { document } = dom.window;
  t3.createController(document, dom.window).init();
  const list = document.getElementById("chatsThreadList");
  const rows = list.querySelectorAll("[data-chat-tid]");
  const key = (k, extra = {}) => list.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: k, bubbles: true, ...extra }));
  assert.equal(list.getAttribute("data-keyboard-nav"), "true");
  rows[0].focus();
  key("ArrowDown");
  assert.equal(document.activeElement, rows[1]);
  key("ArrowDown", { ctrlKey: true });
  assert.equal(document.activeElement, rows[1]);
  key("End");
  assert.equal(document.activeElement, rows[2]);
  key("k");
  assert.equal(document.activeElement, rows[1]);
  key("/");
  assert.equal(document.activeElement.id, "chatsRagSearchInput");
  dom.window.close();
});

test("index.html emits data-chat-updated on thread rows and loads the T3 module and stylesheet", () => {
  assert.match(html, /const updatedAttr = ' data-chat-updated="' \+ esc\(/);
  assert.match(html, /isActAttr \+ updatedAttr \+ '>'/);
  assert.match(html, /<link rel="stylesheet" href="assets\/styles\/t3-text-threads\.css">/);
  assert.match(html, /<script defer src="assets\/t3_text_threads\.js"><\/script>/);
  const rs = readFileSync(join(ROOT, "rust", "crates", "fw-daemon", "src", "web_host_routes", "web_ui", "embedded_assets.rs"), "utf8");
  assert.ok(rs.includes('"t3_text_threads.js"'), "JS registered for embedded installs");
});

test("remote storage events and age refresh ticks are render-only and never echo localStorage writes", () => {
  const now = Date.now();
  const dom = makeDom({ now, storage: { [t3.SEEN_KEY + ".baseline"]: String(now - 3_600_000) } });
  const { document, window: win } = dom.window;
  let ageTick = null;
  win.fwVisibleInterval = (fn) => { ageTick = fn; };
  const ctl = t3.createController(document, win);
  ctl.init();

  const writes = [];
  const origSetItem = win.localStorage.setItem.bind(win.localStorage);
  win.localStorage.setItem = (k, v) => { writes.push([k, v]); return origSetItem(k, v); };

  // Simulate another tab updating SEEN_KEY and DENSITY_KEY and CUSTOM_LAYOUT_KEY
  win.dispatchEvent(new win.StorageEvent("storage", {
    key: t3.SEEN_KEY,
    newValue: JSON.stringify({ a: now - 10_000, b: now + 5_000 }),
  }));
  assert.equal(writes.length, 0, "remote SEEN_KEY storage event must not re-write localStorage");
  assert.equal(document.querySelector('[data-chat-tid="b"]').classList.contains("is-unread"), false);

  win.dispatchEvent(new win.StorageEvent("storage", {
    key: t3.CUSTOM_LAYOUT_KEY,
    newValue: JSON.stringify({ name: "Focus", base: "cards", showAge: false, showUnread: false, showMeta: false }),
  }));
  assert.equal(writes.length, 0, "remote CUSTOM_LAYOUT_KEY storage event must not re-write localStorage");

  assert.equal(typeof ageTick, "function", "age refresh interval registered");
  ageTick();
  assert.equal(writes.length, 0, "age refresh tick must not write localStorage");
  dom.window.close();
});

test("named editable custom thread layout persists, applies base density and row options", () => {
  const now = Date.now();
  const dom = makeDom({ now, storage: { [t3.SEEN_KEY + ".baseline"]: String(now - 3_600_000) } });
  const { document, localStorage } = dom.window;
  const ctl = t3.createController(document, dom.window);
  ctl.init();

  const editBtn = document.getElementById("chatsLayoutEditBtn");
  assert.ok(editBtn, "layout editor trigger mounted");
  editBtn.click();

  const name = document.querySelector('[data-layout-field="name"]');
  assert.equal(document.activeElement, name);
  assert.equal(editBtn.getAttribute("aria-expanded"), "true");
  name.value = "Discard";
  name.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  assert.equal(document.activeElement, editBtn);
  assert.equal(editBtn.getAttribute("aria-expanded"), "false");
  assert.equal(localStorage.getItem(t3.CUSTOM_LAYOUT_KEY), null);
  editBtn.click();
  const form = document.getElementById("chatsLayoutEditor");
  assert.equal(form.previousElementSibling.className, "fw-chats-sb-head");
  assert.equal(document.activeElement.value, "Custom");
  assert.ok(form, "layout editor form opened");
  form.querySelector('[data-layout-field="name"]').value = "Focus Mode";
  form.querySelector('[data-layout-field="base"]').value = "cards";
  form.querySelector('[data-layout-field="showAge"]').checked = false;
  form.querySelector('[data-layout-field="showUnread"]').checked = false;
  form.querySelector('[data-layout-field="showMeta"]').checked = false;
  form.dispatchEvent(new dom.window.Event("submit", { cancelable: true }));

  assert.equal(document.activeElement, editBtn);
  assert.equal(editBtn.getAttribute("aria-expanded"), "false");
  assert.equal(ctl.density, "custom");
  assert.equal(localStorage.getItem(t3.DENSITY_KEY), "custom");
  assert.deepEqual(JSON.parse(localStorage.getItem(t3.CUSTOM_LAYOUT_KEY)), {
    name: "Focus Mode",
    base: "cards",
    showAge: false,
    showUnread: false,
    showMeta: false,
  });
  assert.ok(document.body.classList.contains("fw-thread-density-cards"));
  assert.ok(document.body.classList.contains("fw-thread-density-custom"));
  assert.ok(document.body.classList.contains("fw-thread-hide-meta"));
  assert.equal(document.body.getAttribute("data-thread-layout-name"), "Focus Mode");

  const rowB = document.querySelector('[data-chat-tid="b"]');
  assert.equal(rowB.querySelector(".fw-t3-row-age"), null, "age hidden by custom layout");
  assert.equal(rowB.querySelector(".fw-t3-row-unread"), null, "unread dot hidden by custom layout");
  assert.equal(rowB.classList.contains("is-unread"), false);
  dom.window.close();
});

test("confirmSeen rejects hidden tabs, invalid timestamps and never uses wall clock", () => {
  const now = Date.now();
  const revMs = now - 120_000;
  const dom = makeDom({ now, storage: { [t3.SEEN_KEY + ".baseline"]: String(now - 3_600_000) } });
  const { document, localStorage } = dom.window;
  const ctl = t3.createController(document, dom.window);
  ctl.init();
  const rowB = document.querySelector('[data-chat-tid="b"]');
  assert.equal(ctl.markSeen("b"), false, "missing timestamp never writes wall time");
  assert.equal(ctl.confirmSeen("b", ""), false);
  assert.equal(ctl.confirmSeen("b", "not-a-date"), false);
  assert.equal(localStorage.getItem(t3.SEEN_KEY), null);
  Object.defineProperty(document, "hidden", { value: true, configurable: true });
  assert.equal(ctl.confirmSeen("b", new Date(revMs).toISOString()), false, "hidden redraw never marks seen");
  assert.equal(localStorage.getItem(t3.SEEN_KEY), null);
  assert.equal(rowB.classList.contains("is-unread"), true);
  Object.defineProperty(document, "hidden", { value: false, configurable: true });
  assert.equal(ctl.confirmSeen("b", new Date(revMs).toISOString()), true);
  assert.equal(JSON.parse(localStorage.getItem(t3.SEEN_KEY)).b, revMs, "advances to exact revision, not wall time");
  assert.equal(rowB.classList.contains("is-unread"), false);
  dom.window.close();
});

test("loadThread keeps thread unread on HTTP 503, stale fallback, superseded load and hidden tab, clearing only on visible retry", async () => {
  const vm = require("node:vm");
  const now = Date.now();
  const revIso = new Date(now - 60_000).toISOString();
  const dom = makeDom({ now, storage: { [t3.SEEN_KEY + ".baseline"]: String(now - 3_600_000) } });
  const { document, window: win, localStorage } = dom.window;
  const ctl = t3.createController(document, win);
  ctl.init();
  win.FwT3TextThreads = { controller: ctl };

  const loadThreadSrc = readFileSync(join(ROOT, "web", "assets", "bundles", "console-polish", "11-fw-reply-t3.js"), "utf8");
  const fnStart = loadThreadSrc.indexOf("  async function loadThread(");
  const fnBody = loadThreadSrc.slice(fnStart);
  const stream = document.createElement("div");
  document.body.appendChild(stream);
  let nextFetch = async () => ({ ok: false, status: 503, json: async () => ({}) });
  const cache = new Map();
  let rendered = 0;
  const ctx = {
    window: win, document, AbortController, Map, Set, Date, Array, Error, Number, String, JSON,
    Boolean, Math, Promise, setTimeout, clearTimeout,
    activeThreadId: null, isDockedOrch: false, orchStream: null, streamEl: stream,
    titleEl: null, orchTitleEl: null, srcTagEl: null,
    allThreads: [{ id: "b", thread_id: "b", title: "B", updated_at: revIso }],
    archivedThreads: [], allSchedules: [], t3Snapshot: [], t3Page: [], nativeT3: null,
    MAIN_CONSOLE_ID: "main-console", localThreadsCache: cache,
    setDrawerOpen() {}, saveMainConsoleSnapshot() {},
    clearThreadLoad() { if (ctx.loadThread._abort) { ctx.loadThread._abort.abort("superseded"); ctx.loadThread._abort = null; } return null; },
    setActiveChatThread(tid) { ctx.activeThreadId = tid; },
    renderThreadList() {}, reattachWorkingTurn() {},
    threadHistoryUrl: (tid) => "/v1/threads/" + tid,
    fwPickThreadMessages: (server, cached) => (server.length ? server : cached),
    fwSyncThreadCache: (c, tid, msgs) => c.set(String(tid), msgs),
    budgetConfirmedHistory() {},
    renderConversation() { rendered += 1; },
    fetch: (url, init) => nextFetch(url, init),
    loadV1Routes: async () => ({}),
    threadsRouteBase: () => "/v1/threads",
    fetchChatList: async () => ({}),
    findSubagentById: () => null,
    renderSubagentThreadFallback: () => false,
    restoreMainConsoleView() {},
    formatThreadSource: () => "Native",
    esc: (s) => String(s),
    fwAfterPaint: (fn) => fn(),
  };
  vm.runInNewContext(fnBody, ctx);

  // 1. HTTP 503 with no cache
  await ctx.loadThread("b", null, null, { silent: true });
  assert.equal(localStorage.getItem(t3.SEEN_KEY), null);
  assert.equal(document.querySelector('[data-chat-tid="b"]').classList.contains("is-unread"), true);

  // 2. HTTP 503 with stale cache fallback
  cache.set("b", [{ id: "old", role: "assistant", content: "stale" }]);
  await ctx.loadThread("b", null, null, { silent: true });
  assert.equal(localStorage.getItem(t3.SEEN_KEY), null);
  assert.equal(document.querySelector('[data-chat-tid="b"]').classList.contains("is-unread"), true);

  // 3. Superseded load
  let resolveFirst;
  nextFetch = () => new Promise((resolve) => { resolveFirst = resolve; });
  const first = ctx.loadThread("b", null, null, { silent: true });
  ctx.activeThreadId = "a";
  resolveFirst({ ok: true, status: 200, json: async () => ({ thread: { id: "b", updated_at: revIso }, messages: [{ id: "m1", role: "assistant", content: "hi" }] }) });
  await first;
  assert.equal(localStorage.getItem(t3.SEEN_KEY), null);
  assert.equal(document.querySelector('[data-chat-tid="b"]').classList.contains("is-unread"), true);

  // 4. Hidden tab redraw
  Object.defineProperty(document, "hidden", { value: true, configurable: true });
  nextFetch = async () => ({ ok: true, status: 200, json: async () => ({ thread: { id: "b", updated_at: revIso }, messages: [{ id: "m1", role: "assistant", content: "hi" }] }) });
  await ctx.loadThread("b", null, null, { silent: true });
  assert.equal(localStorage.getItem(t3.SEEN_KEY), null);
  assert.equal(document.querySelector('[data-chat-tid="b"]').classList.contains("is-unread"), true);

  // 5. Successful visible retry
  Object.defineProperty(document, "hidden", { value: false, configurable: true });
  await ctx.loadThread("b", null, null, { silent: true });
  assert.equal(JSON.parse(localStorage.getItem(t3.SEEN_KEY)).b, Date.parse(revIso));
  assert.equal(document.querySelector('[data-chat-tid="b"]').classList.contains("is-unread"), false);
  assert.ok(rendered >= 2);
  dom.window.close();
});
