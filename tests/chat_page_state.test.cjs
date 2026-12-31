const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const path = require("node:path");
const read = file => fs.readFileSync(path.join(__dirname, "../web", file), "utf8");
const html = require("./support/web_page.cjs").dashboardPage().replaceAll("\r\n", "\n");
function section(a, b) {
  const start = html.indexOf(a), end = html.indexOf(b, start);
  assert.ok(start >= 0 && end > start, a);
  return html.slice(start, end);
}

test("steering follows the visible thread and ignores a stale legacy turn", async () => {
  const sent = [];
  const window = { __fwActiveChatThreadId: "b", __fwWorkingTurn: { threadId: "a", promptId: "old" },
    __fwWorkingTurns: new Map([["b", { threadId: "b", promptId: "current" }]]) };
  const ctx = { window, demo: false, addEntry() {}, STEER_STATE_WAITING: "waiting",
    fetch: async (_, options) => { sent.push(JSON.parse(options.body).prompt_id); throw Error("offline"); } };
  vm.runInNewContext(section("const _fwTurnKey =", "async function dispatchLiveOrchPrompt(")
    + section("function steerActiveTurn(", "window.__fwOrchSteer ="), ctx);
  await ctx.steerActiveTurn("hello", "q");
  window.__fwWorkingTurns.clear();
  assert.equal(ctx.steerActiveTurn("hello", "q"), false);
  assert.deepEqual(sent, ["current"]);
});

test("empty attachments leave valid chips intact", () => {
  const chips = [];
  const ctx = { window: {}, state: { attachments: [null, "valid", undefined] },
    document: { createElement: () => ({ appendChild() {}, setAttribute() {}, addEventListener() {} }) },
    $: id => id === "composerChips" && { appendChild: chip => chips.push(chip.title) } };
  vm.runInNewContext(section("function renderAttachments()", "/*") + "renderAttachments()", ctx);
  assert.deepEqual(chips, ["valid"]);
});

test("New Chat supersedes T3 loads and clears delegate state", () => {
  const controller = new AbortController();
  const ctx = { window: {}, nativeT3: {}, loadThread: { _abort: controller }, activeThreadId: "old",
    MAIN_CONSOLE_ID: "main", isDockedOrch: false, streamEl: { _fwDelegate: {} },
    titleEl: {}, orchTitleEl: null, srcTagEl: {}, allThreads: [], renderThreadList() {}, setDrawerOpen() {},
    document: { getElementById() {} } };
  vm.runInNewContext(require("./chat_thread_selection.cjs")(html)
    + section("function resetToNewChat()", "if (newBtn)") + "resetToNewChat()", ctx);
  assert.equal(ctx.activeThreadId, null);
  assert.equal(ctx.nativeT3, null);
  assert.equal(ctx.loadThread._abort, null);
  assert.equal(controller.signal.aborted, true);
  assert.equal(ctx.streamEl._fwDelegate, null);
});
