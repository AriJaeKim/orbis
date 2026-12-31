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

async function mediaClient(t) {
  const ctx = client(t, false);
  // Use the generated route builder inside the browser fixture.
  ctx.routeModule = await import("data:text/javascript;base64," +
    Buffer.from(read("assets/generated/v1-routes.js")).toString("base64"));
  vm.runInContext(read("assets/thread_documents.js") + "\n" +
    read("assets/thread_media.js").replace('import("./generated/v1-routes.js")', "window.routeModule"), ctx);
  // jsdom has no modal methods. Keep the real DOM and MutationObserver.
  ctx.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  ctx.HTMLDialogElement.prototype.close = function () {
    if (!this.open) return;
    this.open = false;
    this.dispatchEvent(new ctx.Event("close"));
  };
  return ctx;
}

test("recorded upload IDs and passive Markdown render once per message without changing copy text", async t => {
  const ctx = await mediaClient(t);
  const legacy = "Look\n\n![Front](/v1/uploads/att-front.png)";
  const rows = [
    { role: "user", id: "photo", content: "", metadata: { upload_ids: ["att-front.png"] } },
    { role: "user", id: "mixed", content: legacy, metadata: { upload_ids: ["att-front.png", "att-back.jpg", "att-back.jpg"] } },
    { role: "user", id: "legacy", content: "![Old](uploads/att-old.gif)" },
  ];
  const route = "/v1/media/local?path=%2Fv1%2Fuploads%2F";
  let first;
  for (let poll = 0; poll < 2; poll++) {
    ctx.renderConversation("chat", {}, rows, []);
    assert.deepEqual([...ctx.stream.querySelectorAll("img")].map(img => img.src),
      ["att-front.png", "att-front.png", "att-back.jpg", "att-old.gif"].map(id => route + id));
    assert.deepEqual([...ctx.stream.querySelectorAll(".orch-entry")].map(row => row.dataset.rawMessage),
      ["", legacy, rows[2].content]);
    assert.equal(ctx.stream.querySelectorAll(".fw-media-download").length, 4);
    const current = ctx.stream.querySelector("img");
    if (first) assert.equal(current, first);
    first = current;
  }
  rows[0].metadata.upload_ids = ["att-replaced.webp"];
  ctx.renderConversation("chat", {}, rows, []);
  assert.equal(ctx.stream.querySelector("img").src, route + "att-replaced.webp");
  assert.equal(first.isConnected, false);
});

test("T3 image-only turns and assistant images survive transcript refresh", async t => {
  const ctx = await mediaClient(t);
  const rows = ["user", "assistant"].map((role, i) => ({
    role, message_id: "row-" + i, content: i ? "Done" : "", attachments: [{ type: "image", id: "pic_" + i, name: "demo.png" }]
  }));
  let first;
  for (let i = 0; i < 2; i++) {
    ctx.renderConversation("t3:1", {}, rows, [], true);
    await new Promise(setImmediate);
    assert.deepEqual(Array.from(ctx.stream.querySelectorAll("img"), img => img.getAttribute("src")),
      rows.map(row => "/v1/integrations/t3/attachments/" + row.attachments[0].id));
    const current = ctx.stream.querySelector("img");
    if (first) assert.equal(current, first);
    first = current;
  }
  first.closest("article").querySelector("button").focus();
  const previous = ctx.document.activeElement;
  rows[1].attachments[0].id = "changed";
  ctx.renderConversation("t3:1", {}, rows, [], true);
  await new Promise(setImmediate);
  assert.equal(ctx.stream.querySelector("img"), first);
  assert.equal(ctx.document.activeElement, previous);
  assert.match(ctx.stream.querySelectorAll("img")[1].src, /attachments\/changed$/);
  ctx.renderConversation("t3:2", {}, rows.slice(0, 1), [], true);
  await new Promise(setImmediate);
  assert.notEqual(ctx.stream.querySelector("img"), first);
  assert.equal(ctx.stream.querySelectorAll("img").length, 1);
});

test("image-only zoom survives reorder and closes on removal, replacement and thread switches", async t => {
  const ctx = await mediaClient(t);
  const photo = { role: "user", message_id: "photo", content: "", attachments: [{ type: "image", id: "pic" }] };
  const reply = { role: "assistant", message_id: "reply", content: "Done" };
  const render = async (tid, rows) => {
    ctx.renderConversation(tid, {}, rows, [], true);
    await new Promise(setImmediate);
  };
  for (const [tid, rows] of [
    ["t3:1", [reply]],
    ["t3:1", [{ ...photo, attachments: [{ type: "image", id: "new" }] }]],
    ["t3:2", [photo]],
    ["t3:empty", []],
  ]) {
    await render("t3:1", [reply, photo]);
    const thumb = ctx.stream.querySelector(".fw-media-thumb");
    const image = thumb.querySelector("img");
    thumb.click();
    const dialog = ctx.document.querySelector("dialog");
    await render("t3:1", [photo, reply]);
    assert.equal(dialog.open, true);
    assert.equal(dialog.querySelector("img"), image);
    assert.equal(ctx.stream.querySelector(".fw-media-thumb"), thumb);
    await render(tid, rows);
    assert.equal(dialog.open, false, tid);
    assert.equal(ctx.document.querySelector("dialog"), null);
  }
});

test("replacing the first row leaves the unchanged tail mounted", t => {
  const ctx = client(t, false);
  const rows = ["a", "b", "c"].map(id => ({ role: "assistant", id, content: id }));
  ctx.renderConversation("t3:1", {}, rows, [], true);
  const observer = new ctx.MutationObserver(() => {});
  observer.observe(ctx.stream, { childList: true });
  rows[0].content = "edited";
  ctx.renderConversation("t3:1", {}, rows, [], true);
  const removed = Array.from(observer.takeRecords()).flatMap(record => [...record.removedNodes]);
  observer.disconnect();
  assert.deepEqual(removed.map(row => row.dataset.replyId), ["a"]);
  assert.equal(ctx.stream.firstChild.dataset.rawMessage, "edited");
});

test("a focused Copy stays mounted across earlier edits, removal and reorder", t => {
  const ctx = client(t, true);
  const rows = ["a", "b", "c", "d"].map(id => ({ role: "assistant", id, content: id }));
  const [a, b, c, d] = rows;
  const render = list => ctx.renderConversation("t3:1", {}, list, [], true);
  render(rows);
  const copy = ctx.stream.querySelector('[data-reply-id="c"] .fw-md-copy');
  copy.focus();
  let blurs = 0;
  copy.addEventListener("blur", () => blurs++);
  for (const list of [[{ ...a, content: "edited" }, b, c, d], [b, c, d], [c, d, b], [b, d, c]]) {
    render(list);
    assert.deepEqual(Array.from(ctx.stream.children, row => row.dataset.replyId), list.map(m => m.id));
    assert.equal(ctx.document.activeElement, copy);
    assert.equal(blurs, 0);
  }
});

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
  ctx.classifySubStatus = () => ({ tone: "active", bucket: "in_progress" });
  ctx.subStatusLabel = () => "Running";
  ctx.renderConversation("t3:parent", {}, [{ role: "system",
    content: "Delegated task node:delegated-task:abc (Work) in child thread thread:abc [completed]:" }],
    [{ title: "<img src=x>", child_thread_id: "thread:def" }], true);
  assert.equal(ctx.stream.querySelector("img"), null);
  ctx.stream.querySelector(".fw-t3-wake-link").click();
  ctx.stream.querySelector(".fw-chat-subagent-head").click();
  ctx.stream.querySelector(".fw-chat-subagent-open").click();
  assert.deepEqual(opened, ["t3:thread:abc", "t3:thread:def"]);
});

test("subagent cards show a status badge and elapsed time, tick while running and update in place", t => {
  const ctx = client(t, true);
  const T = ctx.fwThreadTranscript;
  const start = Date.parse("2026-12-15T10:00:00Z");
  const agent = { subagent_id: "sub-1", title: "Build", model: "sol", started_at: "2026-12-15T10:00:00Z" };
  const running = T.subagentCard(agent, "Running", "accent", () => {}, true, start + 65000);
  assert.equal(running.dataset.subagentId, "sub-1");
  assert.equal(running.querySelector(".fw-chat-subagent-title").textContent, "Build");
  assert.equal(running.querySelector(".fw-chat-subagent-status").className, "fw-chat-subagent-status is-accent");
  assert.equal(running.querySelector(".tag").textContent, "sol · 1m 5s");
  assert.equal(T.upsertSubagentCard(ctx.stream, running), true);
  T.tickElapsed(ctx.stream, start + 3725000);
  assert.equal(running.querySelector(".fw-chat-subagent-elapsed").textContent, "1h 2m");
  const done = T.subagentCard({ ...agent, completed_at: "2026-12-15T10:00:42Z" }, "Completed", "ok", () => {}, false);
  assert.equal(T.upsertSubagentCard(ctx.stream, done), false);
  assert.equal(ctx.stream.querySelectorAll(".fw-chat-subagent-card").length, 1);
  assert.equal(ctx.stream.querySelector(".fw-chat-subagent-status").textContent, "Completed");
  assert.equal(T.removeSubagentCard(ctx.stream, running.dataset.subagentId), true);
  assert.equal(ctx.stream.querySelectorAll(".fw-chat-subagent-card").length, 0);
  assert.equal(T.removeSubagentCard(ctx.stream, running.dataset.subagentId), false);
  T.upsertSubagentCard(ctx.stream, done);
  T.tickElapsed(ctx.stream, start + 9e6);
  assert.equal(ctx.stream.querySelector(".fw-chat-subagent-elapsed").textContent, "42s");
  // No start time: the card says so instead of showing 0s.
  const unknown = T.subagentCard({ id: "sub-2" }, "", "muted", () => {}, true);
  assert.equal(unknown.querySelector(".tag").textContent, "elapsed unknown");
  assert.equal(unknown.querySelector(".fw-chat-subagent-status").textContent, "Unknown");
});

test("renderConversation marks finished and running T3 children and offers expand only with a message ID", t => {
  const ctx = client(t, false);
  ctx.loadThread = () => {};
  vm.runInContext(section("function classifySubStatus(", "// Aliases bridge"), ctx);
  const picked = [];
  ctx.renderConversation("t3:parent", {}, [
    { message_id: "m1", role: "assistant", content: "Head", truncated: true, total_chars: 40000 },
    { role: "assistant", content: "No id", truncated: true },
  ], [
    { subagent_id: "a", title: "Live", status: "running", started_at: "2026-12-15T10:00:00Z", child_thread_id: "thread:a" },
    { subagent_id: "b", title: "Done", status: "completed", started_at: "2026-12-15T10:00:00Z",
      completed_at: "2026-12-15T10:03:00Z", child_thread_id: "thread:b" },
  ], true, [], message => picked.push(message.message_id));
  const rows = ctx.stream.querySelectorAll(".orch-entry");
  const button = rows[0].querySelector(".fw-chat-expand-message");
  assert.equal(button.textContent, "Expand full message (40,000 characters)");
  assert.equal(rows[0].dataset.rawMessage, "Head");
  assert.equal(rows[1].querySelector(".fw-chat-expand-message"), null);
  assert.equal(rows[1].dataset.rawMessage, "No id [truncated]");
  button.click();
  assert.deepEqual(picked, ["m1"]);
  // Only running children render inline; finished ones live in the Subthreads tray.
  const inline = ctx.stream.querySelectorAll(".fw-chat-subagent-card");
  assert.equal(inline.length, 1);
  const live = inline[0];
  assert.equal(live.dataset.subagentId, "a");
  assert.ok(live.querySelector(".fw-chat-subagent-elapsed").dataset.startedMs);
  const done = ctx.chatSubagentCard({ subagent_id: "b", title: "Done", status: "completed",
    started_at: "2026-12-15T10:00:00Z", completed_at: "2026-12-15T10:03:00Z", child_thread_id: "thread:b" }, true);
  assert.equal(done.querySelector(".fw-chat-subagent-elapsed").dataset.startedMs, undefined);
  assert.equal(done.querySelector(".fw-chat-subagent-elapsed").textContent, "3m 0s");
  assert.equal(done.querySelector(".fw-chat-subagent-status").className, "fw-chat-subagent-status is-ok");
  // Without an expand handler the cut stays visible as text.
  ctx.renderConversation("t3:parent", {}, [{ message_id: "m1", role: "assistant", content: "Head", truncated: true }], [], true);
  assert.equal(ctx.stream.querySelector(".orch-entry").dataset.rawMessage, "Head [truncated]");
});

test("completed commands expand to exact timing, observed exit code and plain text output", t => {
  const ctx = client(t, true);
  const output = "<img src=x onerror=bad> &amp;\n" + "x".repeat(16000);
  ctx.renderConversation("t3:1", {}, messages, [], true, [
    { id: "c", type: "command_execution", summary: "check", status: "completed",
      elapsed_ms: 0, exit_code: 0, output, updated_at: now },
  ]);
  const row = ctx.stream.querySelector(".fw-trace-row");
  assert.equal(row.dataset.status, "done");
  assert.equal(row.open, false);
  assert.doesNotMatch(row.querySelector("summary").textContent, /<img|xxx/);
  row.querySelector("summary").click();
  assert.ok(row.open);
  assert.equal(row.querySelector(".fw-trace-row-detail").textContent,
    "check\nElapsed 0 ms · Exit code 0\nOutput\n" + output);
  assert.equal(row.querySelector("img"), null);
});

test("trace details use only reported terminal fields and keep other tool results private", t => {
  const ctx = client(t, false);
  const command = { type: "command_execution", status: "completed", summary: "check" };
  const [row] = ctx.fwThreadTranscript.project([], [
    command,
    { ...command, output: "ok", elapsed_ms: null, exit_code: null },
    { ...command, exit_code: 3, elapsed_ms: -1, output: { raw: "private" } },
    { ...command, status: "running", elapsed_ms: 10, exit_code: 0, output: "pending" },
    { ...command, type: "dynamic_tool", elapsed_ms: 1225, output: "private", exit_code: 0 },
    { ...command, status: "error", elapsed_ms: 7, stderr: "failed" },
  ], true);
  assert.deepEqual(Array.from(row.activity, step => step.detail), [
    "check", "check\nOutput\nok", "check\nExit code 3", "check",
    "Tool call · check\nElapsed 1225 ms", "check\nElapsed 7 ms\nstderr\nfailed",
  ]);
});

test("long traces expand without splitting a word and show failure output safely", t => {
  const ctx = client(t, true);
  const summary = "check ".repeat(39) + "uninterrupted 🧪 tail";
  ctx.renderConversation("t3:1", {}, messages, [], true, [
    { id: "r", type: "reasoning", summary, updated_at: now },
    { id: "c", type: "command_execution", summary, status: "failed", exit_code: 17,
      elapsed_ms: 19, stderr: "<img src=x>", output: "log", updated_at: now },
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
  assert.equal(rows[1].dataset.status, "error");
  assert.match(rows[1].textContent, /Elapsed 19 ms · Exit code 17\nstderr\n<img src=x>\nOutput\nlog/);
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

test("native Markdown thumbnails and zoom survive older pages, fresh snapshots and new replies", async t => {
  const ctx = await mediaClient(t);
  const rows = ["user", "assistant"].map((role, i) => ({
    role, id: "frame" + i, content: "![Photo](C:/local/frame_" + i + ".png)",
  }));
  const render = async (tid = "chat") => {
    ctx.renderConversation(tid, {}, rows.map(row => ({ ...row })), []);
    await new Promise(setImmediate);
  };
  await render();
  const [first, second] = ctx.stream.querySelectorAll("img");
  assert.ok(first && second);
  second.closest("button").click();
  const dialog = ctx.document.querySelector("dialog");
  assert.equal(dialog.querySelector("img"), second);
  rows.unshift({ role: "assistant", id: "before", content: "Earlier" });
  rows.push({ role: "user", id: "after", content: "New" });
  await render();
  assert.equal(ctx.stream.querySelector("img"), first);
  assert.equal(dialog.open, true);
  assert.equal(dialog.querySelector("img"), second);
  rows[2].content = "![New](C:/local/replacement.png)";
  await render();
  assert.equal(dialog.open, false);
  assert.equal(ctx.stream.querySelector("img"), first);
  assert.match(ctx.stream.querySelectorAll("img")[1].src, /replacement\.png$/);
  await render("other");
  assert.equal(first.isConnected, false);
});

test("timestamped pages reuse one local clock and untouched polls create none", t => {
  const ctx = client(t, true);
  const formatter = vm.runInContext("Intl.DateTimeFormat", ctx);
  let count = 0;
  vm.runInContext("Intl", ctx).DateTimeFormat = new Proxy(formatter, {
    construct(target, args) {
      count++;
      return Reflect.construct(target, args);
    }
  });
  const times = ["2026-12-15T10:15:00Z", 1797329700, 1797329701000, "", "invalid"];
  const rows = times.map((created_at, id) => ({ role: "user", id: "t" + id, content: "Note", created_at }));
  const render = () => ctx.renderConversation("t3:one", {}, rows, [], true);
  render();
  const label = value => new Date(value).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  assert.deepEqual([...ctx.stream.querySelectorAll(".fw-md-ts")].map(el => el.textContent),
    [label(times[0]), label(times[1] * 1000), label(times[2])]);
  assert.equal(count, 1);
  render();
  assert.equal(count, 1);
  rows[1].created_at = "2026-12-15T12:59:00Z";
  render();
  assert.equal(count, 2);
  assert.equal(ctx.stream.children[1].querySelector(".fw-md-ts").textContent, label(rows[1].created_at));
});

test("subagent pills take their identity from any T3 id field", t => {
  const T = client(t).fwThreadTranscript;
  for (const field of ["id", "subagent_id", "run_id", "child_thread_id"]) {
    const card = T.subagentCard({ [field]: "t3:" + field }, "Running", "accent", () => {});
    assert.equal(card.dataset.subagentId, "t3:" + field);
  }
});
