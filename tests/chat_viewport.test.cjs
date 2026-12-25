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

const ROW_PX = 100, VIEW_PX = 500;
// jsdom has no layout: every mounted element is one fixed-height row.
function layout(stream) {
  let top = 0;
  Object.defineProperties(stream, {
    clientHeight: { get: () => VIEW_PX },
    scrollHeight: { get: () => Math.max(VIEW_PX, stream.children.length * ROW_PX) },
    scrollTop: { get: () => top, set: value => { top = Math.max(0, Math.min(value, stream.scrollHeight - VIEW_PX)); } },
  });
  stream.getBoundingClientRect = () => ({ top: 0, bottom: VIEW_PX });
  const Element = stream.ownerDocument.defaultView.Element;
  Element.prototype.getBoundingClientRect = function () {
    const at = [...stream.children].indexOf(this) * ROW_PX - top;
    return { top: at, bottom: at + ROW_PX };
  };
}

function client(t) {
  const dom = new JSDOM("<main></main>", { runScripts: "outside-only" });
  t.after(() => dom.window.close());
  const ctx = dom.getInternalVMContext();
  const stream = ctx.document.querySelector("main");
  layout(stream);
  const frames = [];
  Object.assign(ctx, { stream, frames, orchStream: stream, streamEl: stream, isDockedOrch: false,
    requestAnimationFrame: job => frames.push(job),
    titleEl: null, orchTitleEl: null, srcTagEl: null, isMainConsoleThread: () => false,
    __fwActiveChatThreadId: "chat", isOrchVisible: () => false, ORCH_PAGE: { streamLimit: 160 },
    MAIN_CONSOLE_TITLE: "Main", COPY_FEEDBACK_DURATION_MS: 1400 });
  vm.runInContext(read("assets/chat_viewport.js") + read("assets/chat_execution.js") +
    require("./chat_thread_rows.cjs")(html) +
    section("const FW_PROVIDER_LABELS =", "function getLiveRoutingTelemetry(") +
    section("function getTraceIconMeta(", "function syncOrchWorkingBubble(") +
    section("function addEntry(", "function setStatus(label, tone, model") +
    section("function esc(s) {", "function setDrawerOpen(") +
    section("function fwThreadMessageKind(role)", "// Server state wins.") +
    section("function t3WakeMarkup(", "async function refreshNativeT3(") +
    section("function appendInlineRich(", "// 1. Compact Auto pill") +
    section("const historyId =", "function joinHistory(") +
    section("function renderConversation(", "window.__fwLoadChatThread ="), ctx);
  return ctx;
}

const messages = (from, to) => Array.from({ length: to - from }, (_, i) =>
  ({ id: "m" + (from + i), role: (from + i) % 2 ? "assistant" : "user", content: "text " + (from + i) }));
const ids = ctx => [...ctx.stream.querySelectorAll(".orch-entry")].map(row => row.dataset.replyId);
const render = (ctx, rows, tid = "chat", delegates = []) => ctx.renderConversation(tid, {}, rows, delegates);
const bottom = stream => stream.scrollHeight - VIEW_PX;

test("a chat opens at the bottom and a scrolled-up reader is not moved by refreshes", t => {
  const ctx = client(t);
  render(ctx, messages(0, 20));
  assert.equal(ctx.stream.scrollTop, bottom(ctx.stream));
  render(ctx, messages(0, 22));
  assert.equal(ctx.stream.scrollTop, bottom(ctx.stream), "a reader at the bottom follows new rows");
  ctx.stream.scrollTop = 300;
  render(ctx, messages(0, 25));
  assert.equal(ctx.stream.scrollTop, 300);
  render(ctx, messages(100, 120), "other");
  assert.equal(ctx.stream.scrollTop, bottom(ctx.stream), "another chat starts at its own bottom");
  ctx.stream.scrollTop = 100;
  ctx.fwChatViewport.reset(ctx.stream);
  render(ctx, messages(100, 120), "other");
  assert.equal(ctx.stream.scrollTop, bottom(ctx.stream), "reopening starts at the bottom");
});

test("only a tail of a long transcript is mounted and older rows load on request", t => {
  const ctx = client(t);
  render(ctx, messages(0, 200));
  assert.equal(ids(ctx).length, 40);
  assert.equal(ids(ctx)[0], "m160");
  const kept = ctx.stream.querySelector('[data-reply-id="m199"]');
  render(ctx, messages(0, 201));
  assert.deepEqual([ids(ctx).length, ids(ctx)[0]], [40, "m161"], "the tail stays bounded");
  assert.equal(ctx.stream.querySelector('[data-reply-id="m199"]'), kept);

  ctx.stream.scrollTop = 200;
  const first = ids(ctx)[0];
  ctx.stream.querySelector(".fw-chat-window-bar button").click();
  assert.equal(ids(ctx).length, 80);
  assert.equal(ids(ctx)[40], first);
  assert.equal(ctx.stream.scrollTop, 200 + 40 * ROW_PX, "the visible row stays in place");
  const revealed = ctx.stream.querySelector('[data-reply-id="m121"]');
  render(ctx, messages(0, 205));
  assert.equal(ids(ctx)[0], "m121", "a refresh keeps the revealed rows while scrolled up");
  assert.equal(ctx.stream.querySelector('[data-reply-id="m121"]'), revealed);

  for (let i = 0; i < 4; i++) ctx.stream.querySelector(".fw-chat-window-bar button")?.click();
  assert.equal(ids(ctx).length, 205);
  assert.equal(ctx.stream.querySelector(".fw-chat-window-bar"), null);
});

test("a prepended server page mounts one more tail of rows", t => {
  const ctx = client(t);
  render(ctx, messages(100, 140));
  ctx.stream.scrollTop = 0;
  ctx.fwChatViewport.reveal(ctx.stream);
  render(ctx, messages(0, 140));
  assert.deepEqual([ids(ctx)[0], ids(ctx).length], ["m60", 80]);
});

test("delegated work is a collapsed pill whose open state survives live refreshes", t => {
  const ctx = client(t);
  const opened = [];
  ctx.classifySubStatus = () => ({ tone: "accent", bucket: "in_progress" });
  ctx.subStatusLabel = () => "Running";
  ctx.__fwOpenSubagentInspector = id => opened.push(id);
  const delegate = { id: "run-1", title: "Build", model: "sonnet", task: "<b>Compile</b> it" };
  render(ctx, messages(0, 2), "chat", [delegate]);
  const find = selector => ctx.stream.querySelector(".fw-chat-subagent-card " + selector);
  assert.equal(find(".fw-chat-subagent-head").getAttribute("aria-expanded"), "false");
  assert.equal(find(".fw-chat-subagent-body").hidden, true);
  assert.equal(find(".fw-chat-subagent-detail"), null, "details are built on first expand");
  assert.ok(find(".led.is-spinning"));

  find(".fw-chat-subagent-head").click();
  assert.equal(find(".fw-chat-subagent-body").hidden, false);
  assert.match(find(".fw-chat-subagent-detail").textContent, /Task: <b>Compile<\/b> it/);
  assert.deepEqual(opened, [], "expanding does not navigate");
  render(ctx, messages(0, 3), "chat", [{ ...delegate, output: "half done" }]);
  assert.equal(find(".fw-chat-subagent-body").hidden, false);
  assert.match(find(".fw-chat-subagent-body").textContent, /Output: half done/);
  find(".fw-chat-subagent-open").click();
  assert.deepEqual(opened, ["run-1"]);

  find(".fw-chat-subagent-head").click();
  render(ctx, messages(0, 4), "chat", [delegate]);
  assert.equal(find(".fw-chat-subagent-body").hidden, true, "a closed pill is not forced open");
});

test("frame jobs commit once per frame with the latest value", t => {
  const ctx = client(t);
  const ran = [];
  for (let i = 0; i < 50; i++) ctx.fwChatViewport.frame("row", () => ran.push(i));
  ctx.fwChatViewport.frame("other", () => ran.push("other"));
  assert.deepEqual(ran, []);
  assert.equal(ctx.frames.length, 1);
  ctx.frames.shift()();
  assert.deepEqual(ran, [49, "other"]);
});

test("hidden pages and panels defer one job until they are visible", t => {
  const ctx = client(t);
  let state = "hidden";
  Object.defineProperty(ctx.document, "visibilityState", { get: () => state, configurable: true });
  const ran = [];
  assert.equal(ctx.fwChatViewport.defer(null, "poll", () => ran.push("old")), true);
  assert.equal(ctx.fwChatViewport.defer(null, "poll", () => ran.push("new")), true);
  state = "visible";
  ctx.document.dispatchEvent(new ctx.Event("visibilitychange"));
  assert.deepEqual(ran, ["new"]);
  assert.equal(ctx.fwChatViewport.defer(null, "poll", () => ran.push("direct")), false);

  ctx.document.body.innerHTML = '<section class="tab-panel"><div id="inner"></div></section>';
  const inner = ctx.document.getElementById("inner");
  assert.equal(ctx.fwChatViewport.defer(inner, "panel", () => ran.push("panel")), true);
  inner.parentNode.classList.add("is-active");
  ctx.dispatchEvent(new ctx.Event("fw-tab-change"));
  assert.deepEqual(ran, ["new", "panel"]);
});

test("long sidebar groups mount one page and remember how far they were opened", t => {
  const ctx = client(t);
  const items = Array.from({ length: 75 }, (_, i) => i);
  const build = i => Object.assign(ctx.document.createElement("i"), { textContent: String(i) });
  const mount = () => {
    const box = ctx.document.createElement("div");
    ctx.fwChatViewport.paged(box, items, build, "group");
    return box;
  };
  let box = mount();
  assert.equal(box.querySelectorAll("i").length, 30);
  box.querySelector("button").click();
  assert.equal(box.querySelectorAll("i").length, 60);
  assert.equal(box.querySelector("button").textContent, "Show 15 more");
  box = mount();
  assert.equal(box.querySelectorAll("i").length, 60);
  box.querySelector("button").click();
  assert.equal(box.querySelector("button"), null);
});

test("the page loads the viewport module before the transcript and serves it", () => {
  assert.ok(html.indexOf('src="/assets/chat_viewport.js"') < html.indexOf('src="/assets/thread_transcript.js"'));
  const assets = readFileSync(join(__dirname,
    "../rust/crates/fw-daemon/src/web_host_routes/web_ui/embedded_assets.rs"), "utf8");
  assert.match(assets, /"chat_viewport\.js"/);
});

test("an early flush cancels the scheduled frame and a failing deferred job does not block the rest", t => {
  const ctx = client(t);
  const cancelled = [], errors = [], ran = [];
  ctx.cancelAnimationFrame = handle => cancelled.push(handle);
  ctx.console.error = error => errors.push(error.message);
  ctx.fwChatViewport.frame("row", () => ran.push("row"));
  ctx.fwChatViewport.flush();
  ctx.fwChatViewport.flush();
  assert.deepEqual([ran, cancelled], [["row"], [1]]);

  let state = "hidden";
  Object.defineProperty(ctx.document, "visibilityState", { get: () => state, configurable: true });
  ctx.fwChatViewport.defer(null, "bad", () => { throw new Error("boom"); });
  ctx.fwChatViewport.defer(null, "good", () => ran.push("good"));
  state = "visible";
  ctx.document.dispatchEvent(new ctx.Event("visibilitychange"));
  assert.deepEqual([ran, errors], [["row", "good"], ["boom"]]);
});

test("the server's older bar stays hidden until every loaded row is mounted", async t => {
  const ctx = client(t);
  vm.runInContext(read("assets/state_classes.js"), ctx);
  await new Promise(resolve => setTimeout(resolve));
  render(ctx, messages(0, 60));
  const older = ctx.document.createElement("div");
  older.className = "fw-thread-older-bar";
  ctx.stream.prepend(older);
  await Promise.resolve();
  assert.ok(older.classList.contains("fw-before-window"));
  ctx.stream.querySelector(".fw-chat-window-bar button").click();
  assert.equal(ctx.stream.querySelector(".fw-chat-window-bar"), null);
  assert.ok(!older.classList.contains("fw-before-window"), "shown before the scroll position is restored");
  await Promise.resolve();
  assert.ok(!older.classList.contains("fw-before-window"));
});

test("reloading a long Main Console neither saves nor keeps a stale window bar", t => {
  const ctx = client(t);
  ctx.MAIN_CONSOLE_ID = "main";
  ctx.renderGeminiEmptyState = () => {};
  vm.runInContext(section("function saveMainConsoleSnapshot()", "// Card time in the message-history format") +
    section("function paintMainHistory(", "function threadHistoryUrl("), ctx);
  const bars = () => [...ctx.stream.querySelectorAll(".fw-chat-window-bar")];
  render(ctx, messages(0, 60), "main");
  assert.equal(bars().length, 1);
  ctx.saveMainConsoleSnapshot();
  assert.ok(ctx.__fwSavedMainConsoleHtml.length);
  assert.ok(!ctx.__fwSavedMainConsoleHtml.some(el => el.matches(".fw-chat-window-bar")));

  const older = ctx.document.createElement("div");
  older.className = "fw-thread-older-bar";
  ctx.stream.prepend(older);
  ctx.paintMainHistory(ctx.stream, messages(0, 60));
  assert.equal(bars().length, 1);
  assert.notEqual(ctx.stream.lastElementChild, bars()[0], "no stale bar below the newest row");
});
