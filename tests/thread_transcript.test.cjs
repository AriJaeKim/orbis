const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const read = path => readFileSync(join(__dirname, "../web", path), "utf8");
const html = read("index.html");
function section(from, to) {
  const start = html.indexOf(from);
  const end = html.indexOf(to, start);
  assert.ok(start >= 0 && end > start, from);
  return html.slice(start, end);
}

function client(t, docked) {
  const dom = new JSDOM("<main></main>", { runScripts: "outside-only" });
  t.after(() => dom.window.close());
  const ctx = dom.getInternalVMContext();
  const stream = ctx.document.querySelector("main");
  Object.assign(ctx, { stream, orchStream: stream, streamEl: stream, isDockedOrch: docked,
    titleEl: null, orchTitleEl: null, srcTagEl: null, isMainConsoleThread: () => false,
    __fwActiveChatThreadId: "chat", isOrchVisible: () => false, ORCH_PAGE: { streamLimit: 160 },
    MAIN_CONSOLE_TITLE: "Main", COPY_FEEDBACK_DURATION_MS: 1400 });
  vm.runInContext(read("assets/chat_execution.js") + require("./chat_thread_rows.cjs")(html) +
    section("const FW_PROVIDER_LABELS =", "function getLiveRoutingTelemetry(") +
    section("function getTraceIconMeta(", "function syncOrchWorkingBubble(") +
    section("function addEntry(", "function setStatus(label, tone, model") +
    section("function esc(s) {", "function setDrawerOpen(") +
    section("function fwThreadMessageKind(role)", "// Server state wins.") +
    section("function t3WakeMarkup(", "async function refreshNativeT3(") +
    section("function appendInlineRich(", "// 1. Compact Auto pill") +
    section("function renderConversation(", "window.__fwLoadChatThread ="), ctx);
  return ctx;
}

const now = "2026-12-15T10:15:00Z";
const messages = [
  { message_id: "u", role: "user", content: "Review", created_at: Date.parse(now) },
  { message_id: "a", role: "assistant", model: "sol", created_at: "2026-12-15T10:16:00Z",
    content: "## Review\n\n**OK** <img onerror=bad> [bad](javascript:alert)" },
];

for (const docked of [true, false]) {
  test("live, saved and T3 rows share the same body and actions, docked=" + docked, async t => {
    const ctx = client(t, docked);
    const { stream } = ctx;
    const live = ctx.addEntry("assistant", "sol", messages[1].content, { model: "sol" }).row;
    const writes = [];
    ctx.navigator.clipboard = { writeText: async text => writes.push(text) };
    ctx.renderConversation("chat", {}, messages, []);
    const saved = stream.innerHTML;
    ctx.renderConversation("chat", {}, messages, [], true);
    assert.equal(stream.innerHTML, saved);
    const [user, reply] = stream.children;
    assert.equal(user.dataset.kind, "user");
    assert.equal(user.querySelector("strong").textContent, "You");
    assert.ok(user.querySelector(".fw-md-ts").textContent);
    assert.equal(reply.dataset.kind, "assistant");
    assert.equal(reply.dataset.replyId, "a");
    assert.equal(reply.querySelector(".fw-md").innerHTML, live.querySelector(".fw-md").innerHTML);
    assert.equal(reply.querySelector(".fw-md strong").textContent, "OK");
    assert.equal(reply.querySelector(".fw-md-usage").textContent, "sol");
    assert.equal(stream.querySelector("img,script,a[href^='javascript:']"), null);
    reply.querySelector(".fw-md-copy").click();
    await Promise.resolve();
    assert.deepEqual(writes, [messages[1].content]);
  });
}

test("tool and thinking steps retain status, escaped detail and expansion across polling", t => {
  const ctx = client(t, true);
  const { stream } = ctx;
  const traces = [
    { id: "r", type: "reasoning", status: "completed", updated_at: now, summary: "Reviewing" },
    { id: "c", type: "command_execution", status: "running", updated_at: now, summary: "<img src=x onerror=bad>" },
  ];
  ctx.renderConversation("t3:1", {}, messages, [], true, traces);
  const activity = stream.querySelector('[data-kind="assistant"] .fw-reply-activity');
  assert.equal(activity.open, false);
  assert.equal(activity.querySelectorAll(".fw-trace-row").length, 2);
  assert.equal(activity.querySelector("[data-kind=thinking] .fw-trace-title").textContent, "Thinking");
  const tool = activity.querySelector("[data-kind=tool_call]");
  assert.equal(tool.dataset.status, "running");
  assert.equal(tool.querySelector(".fw-trace-row-detail").textContent, traces[1].summary);
  assert.equal(activity.querySelector("img"), null);
  assert.doesNotMatch(activity.textContent, /Prompt routed & completed|0s/);
  activity.open = tool.open = true;
  const restore = ctx.fwThreadTranscript.captureOpen(stream);
  traces[1].status = "failed";
  ctx.renderConversation("t3:1", {}, messages, [], true, traces);
  restore();
  assert.ok(stream.querySelector(".fw-reply-activity[open] .fw-trace-row[open].is-error"));
});

test("unmatched traces stay visible without assigning them to a later turn", t => {
  const ctx = client(t, false);
  const traces = [{ type: "web_search", summary: "Earlier", updated_at: "2026-12-14" },
    { type: "file_change", summary: "Undated" }];
  ctx.renderConversation("t3:1", {}, [messages[0], { role: "tool", content: "Output" }, messages[1]], [], true, traces);
  const rows = [...ctx.stream.children];
  assert.deepEqual(rows.map(row => row.dataset.kind), ["system", "user", "assistant", "system"]);
  assert.match(rows[0].textContent, /Earlier/);
  assert.match(rows[2].textContent, /Output/);
  assert.match(rows[3].textContent, /Undated/);
  ctx.renderConversation("t3:1", {}, [], [], true, traces);
  assert.equal(ctx.stream.querySelectorAll(".fw-trace-row").length, 2);
});

test("T3 subagents and system wakes preserve child navigation without interpreting titles as HTML", t => {
  const ctx = client(t, true);
  const opened = [];
  ctx.loadThread = tid => opened.push(tid);
  ctx.classifySubStatus = () => ({ tone: "active" });
  ctx.subStatusLabel = () => "Running";
  ctx.renderConversation("t3:parent", {}, [{ role: "system",
    content: "Delegated task node:delegated-task:abc (Work) in child thread thread:abc [completed]:" }],
    [{ title: "<img src=x>", child_thread_id: "thread:def" }], true);
  assert.equal(ctx.stream.querySelector("img"), null);
  ctx.stream.querySelector(".fw-t3-wake-link").click();
  ctx.stream.querySelector(".fw-chat-subagent-card").click();
  assert.deepEqual(opened, ["t3:thread:abc", "t3:thread:def"]);
});

test("long traces expand without splitting a word and show failure output safely", t => {
  const ctx = client(t, true);
  const summary = "check ".repeat(39) + "uninterrupted 🧪 tail";
  ctx.renderConversation("t3:1", {}, messages, [], true, [
    { id: "r", type: "reasoning", summary, updated_at: now },
    { id: "c", type: "command_execution", summary, status: "failed", exit_code: 17,
      stderr: "<img src=x>", output: "log", updated_at: now },
  ]);
  const rows = ctx.stream.querySelectorAll(".fw-trace-row");
  assert.equal(rows.length, 2);
  for (const row of rows) {
    assert.match(row.querySelector("summary").textContent, /check…/);
    row.querySelector("summary").click();
    assert.ok(row.open);
    assert.ok(row.querySelector(".fw-trace-row-detail").textContent.startsWith(summary));
    row.querySelector("summary").click();
    assert.equal(row.open, false);
  }
  assert.match(rows[1].textContent, /Exit code 17\nstderr\n<img src=x>\nOutput\nlog/);
  assert.equal(rows[1].querySelector("img"), null);
});

test("delegate traces open the exact T3 child and retain its model and title", t => {
  const ctx = client(t, true);
  const child = "thread:delegated-task:command%3A1";
  let opened;
  ctx.__fwLoadChatThread = id => { opened = id; };
  ctx.renderConversation("t3:1", {}, messages, [], true, [
    { id: "d", type: "dynamic_tool", summary: "t3-code.delegate_task", task_title: "Check",
      provider: "codex", model: "astra", child_thread_id: child, updated_at: now },
  ]);
  const row = ctx.stream.querySelector(".fw-trace-row");
  assert.equal(row.querySelector(".fw-trace-title").textContent, "Check · codex / astra");
  row.querySelector(".orch-starter-chip").click();
  assert.equal(opened, "t3:" + child);
});

test("children follow parents and orphans and cycles remain accessible once", t => {
  const ctx = client(t, true);
  const items = [["child","parent"], ["parent"], ["orphan","outside"], ["a","b"], ["b","a"]]
    .map(([id, parent_thread_id]) => ({ id, parent_thread_id }));
  assert.deepEqual(Array.from(ctx.fwThreadTranscript.nested(items), x => x.id),
    ["parent", "child", "orphan", "a", "b"]);
});
