const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require.resolve("../web/index.html"), "utf8");

function section(start, end) {
  const from = html.indexOf(start);
  const to = html.indexOf(end, from);
  assert.ok(from >= 0 && to > from, start);
  return html.slice(from, to);
}

function node(tag = "div") {
  const el = {
    tag, id: "", type: "", hidden: false, dataset: {}, style: { cssText: "" }, children: [], _text: "", className: "", textWrites: 0, handlers: {},
    classList: { add: name => { el.className = (el.className + " " + name).trim(); } },
    setAttribute() {}, focus() {},
    addEventListener(type, fn) { el.handlers[type] = fn; },
    get textContent() { return el._text; },
    set textContent(value) { el._text = String(value); el.textWrites++; el.children = []; },
    get innerHTML() { throw new Error("innerHTML must never be read"); },
    set innerHTML(_) { throw new Error("innerHTML must never be written"); },
    get lastChild() { return el.children[el.children.length - 1] || null; },
    append(...nodes) { el.children.push(...nodes); },
    appendChild(child) { el.children.push(child); return child; },
    replaceChildren(...nodes) { el.children = nodes; },
    remove() { el.removed = true; },
    matches: sel => sel.startsWith("#") ? el.id === sel.slice(1) : sel.startsWith(".") && el.className.split(/\s+/).includes(sel.slice(1)),
    querySelectorAll(sel) {
      if (!/^[.#][\w-]+$/.test(sel)) return [];
      return el.children.flatMap(child => [...(child.matches(sel) ? [child] : []), ...child.querySelectorAll(sel)]);
    },
    querySelector(sel) { return el.querySelectorAll(sel)[0] || null; }
  };
  return el;
}

function feed({ running = [], allThreads = [], cache = new Map(), activeThreadId = "" } = {}) {
  const stream = node("div");
  const listeners = {};
  const loaded = [];
  const win = { __fwOpenSubagentInspector() {}, addEventListener: (type, fn) => { listeners[type] = fn; } };
  const ctx = vm.createContext({
    document: { createElement: node }, ts: stream, orchStream: stream, streamEl: stream, isDockedOrch: false,
    activeThreadId, MAIN_CONSOLE_ID: "main", orchOutputsCollapsed: false, ORCH_OUTPUTS_COLLAPSED_KEY: "k",
    localStorage: { setItem() {} }, collectRunningItems: () => running.map(it => ({ ...it })),
    t3RunningThreads: () => [], collectOrchestratorOutputItems: () => [], t3Outputs: () => [],
    isRunningStatus: s => s === "running", loadThread: id => loaded.push(id), t3Open() {},
    optimisticSideChats: new Map(), allThreads, localThreadsCache: cache, window: win
  });
  const render = vm.runInContext(section("let lastMainFeedSig =", "function restoreMainConsoleView") + "renderMainConsoleLiveFeed", ctx);
  const finish = detail => listeners["fw:orch-prompt-finished"]({ detail });
  return { stream, render, finish, loaded, win, ctx, setActive: id => { ctx.activeThreadId = id; } };
}

const done = (threadId, reply, extra = {}) => ({ ok: true, threadId, reply, provider: "claude", model: "opus", ...extra });
const finRows = stream => (stream.children[0] ? stream.children[0].querySelectorAll(".orch-feed-finished") : []);

test("a finished thread appears in the Main Console live feed with title and output", () => {
  const { stream, finish } = feed({ allThreads: [{ thread_id: "t1", title: "Fix login bug" }] });
  assert.equal(stream.children.length, 0, "nothing to show yet");
  finish(done("t1", "All fixed. Tests pass."));
  assert.equal(stream.children.length, 1, "feed mounts with no running items");
  const [row] = finRows(stream);
  assert.ok(row, "finished row rendered");
  assert.match(row.textContent + row.querySelector(".orch-feed-fin-body").textContent, /All fixed\. Tests pass\./);
  assert.equal(row.querySelector(".orch-feed-fin-body").textContent, "All fixed. Tests pass.");
  assert.match(row.querySelector(".orch-feed-fin-meta").textContent, /claude · opus · just now/);
  const head = stream.children[0].querySelector(".orch-finished-header");
  assert.equal(head.textContent, "Recently finished (1)");
  const title = row.children[0].children[0].children[1];
  assert.equal(title.textContent, "Fix login bug");
});

test("background completion with Stay in the console still records and renders without switching threads", () => {
  const { stream, finish, loaded } = feed({
    running: [{ id: "r1", title: "Build", model: "opus", source: "T3", snippet: "step 1" }],
    allThreads: [{ thread_id: "bg", title: "Background chat" }], activeThreadId: "main"
  });
  finish(done("bg", "Finished in background"));
  const box = stream.children[0];
  assert.equal(box.querySelectorAll(".orch-feed-run").length, 1, "RUNNING NOW is kept");
  assert.equal(finRows(stream).length, 1);
  const order = box.children.map(c => c.className || c.tag);
  assert.ok(order.indexOf("orch-feed-run") < order.indexOf("orch-feed-finished"), "finished sits below running");
  assert.deepEqual(loaded, [], "completion never navigates away");
});

test("partial, failed or empty completions and the console itself are not recorded", () => {
  const { stream, finish, win } = feed();
  finish(done("t1", "partial text", { partial: true }));
  finish({ ok: false, threadId: "t1", error: "boom" });
  finish(done("t1", "   "));
  assert.equal(win.__fwRecordFinishedThread({ threadId: "main", reply: "x" }), null);
  assert.equal(win.__fwRecordFinishedThread({ threadId: "subs-console", reply: "x" }), null);
  assert.equal(stream.children.length, 0);
});

test("clicking a finished entry opens that thread with loadThread(threadId)", () => {
  const { stream, finish, loaded } = feed();
  finish(done("t9", "hello", { }));
  const [row] = finRows(stream);
  const button = row.children[0];
  assert.equal(button.tag, "button");
  assert.equal(button.type, "button");
  button.handlers.click();
  assert.deepEqual(loaded, ["t9"]);
});

test("dedupes by threadId, newest completion moves to the top and updates the output", () => {
  const { stream, finish } = feed();
  finish(done("a", "first a"));
  finish(done("b", "first b"));
  finish(done("a", "second a"));
  const rows = finRows(stream);
  assert.equal(rows.length, 2, "no duplicate for a");
  assert.equal(rows[0].querySelector(".orch-feed-fin-body").textContent, "second a");
  assert.equal(rows[0].dataset.threadId, "a");
  assert.equal(rows[1].dataset.threadId, "b");
});

test("the recorded list is capped at 12 and the feed shows only a bounded number", () => {
  const { stream, finish, win } = feed();
  for (let i = 0; i < 30; i++) finish(done("t" + i, "reply " + i));
  const rows = finRows(stream);
  assert.ok(rows.length <= 12 && rows.length > 0);
  assert.equal(rows[0].dataset.threadId, "t29", "newest first");
  assert.ok(!rows.some(r => r.dataset.threadId === "t0"), "oldest dropped");
  const stored = win.__fwFinishedThreads();
  assert.equal(stored.length, 12, "store keeps the 12 most recent");
  assert.equal(stored[0].threadId, "t29");
  assert.equal(stored[11].threadId, "t18");
});

test("output previews are bounded to 400 characters with an ellipsis", () => {
  const { stream, finish } = feed();
  finish(done("long", "word ".repeat(300)));
  const text = finRows(stream)[0].querySelector(".orch-feed-fin-body").textContent;
  assert.ok(text.length <= 400, String(text.length));
  assert.ok(text.endsWith("…"));
  finish(done("short", "ok"));
  assert.equal(finRows(stream)[0].querySelector(".orch-feed-fin-body").textContent, "ok");
});

test("markup in titles and replies stays inert text (textContent only)", () => {
  const evil = '<img src=x onerror="alert(1)"><script>alert(2)</script>';
  const { stream, finish } = feed({ allThreads: [{ thread_id: "x", title: evil }] });
  finish(done("x", evil));
  const row = finRows(stream)[0];
  assert.equal(row.querySelector(".orch-feed-fin-body").textContent, evil);
  assert.equal(row.children[0].children[0].children[1].textContent, evil);
  const src = section("if (finishedItems.length) {", "if (orchItems.length) {");
  assert.doesNotMatch(src, /innerHTML|insertAdjacentHTML|outerHTML/);
});

test("recently finished non-console threads from the thread poll are merged without duplicates", () => {
  const now = new Date().toISOString();
  const old = new Date(Date.now() - 3600e3).toISOString();
  const cache = new Map([
    ["p1", [{ role: "user", content: "q" }, { role: "assistant", content: "poll reply" }]],
    ["p2", [{ role: "assistant", content: "stale reply" }]],
    ["p3", [{ role: "user", content: "only a question" }]],
    ["rec", [{ role: "assistant", content: "cache version" }]]
  ]);
  const allThreads = [
    { thread_id: "p1", title: "Polled", status: "completed", updated_at: now },
    { thread_id: "p2", title: "Stale", status: "completed", updated_at: old },
    { thread_id: "p3", title: "No reply", status: "completed", updated_at: now },
    { thread_id: "p4", title: "Still running", status: "running", updated_at: now },
    { thread_id: "main", title: "Main", status: "idle", updated_at: now },
    { thread_id: "rec", title: "Recorded", status: "completed", updated_at: now }
  ];
  const { stream, render, finish } = feed({ allThreads, cache, running: [{ id: "p4", title: "Still running", source: "x" }] });
  finish(done("rec", "live reply"));
  render();
  const ids = finRows(stream).map(r => r.dataset.threadId);
  assert.deepEqual(ids.sort(), ["p1", "rec"]);
  const rec = finRows(stream).find(r => r.dataset.threadId === "rec");
  assert.equal(rec.querySelector(".orch-feed-fin-body").textContent, "live reply", "recorded completion wins over cache");
  const p1 = finRows(stream).find(r => r.dataset.threadId === "p1");
  assert.equal(p1.querySelector(".orch-feed-fin-body").textContent, "poll reply");
});

test("anti-flicker: unchanged polls and text-only changes patch the same finished nodes", () => {
  const { stream, render, finish } = feed({ allThreads: [{ thread_id: "t1", title: "T" }] });
  finish(done("t1", "one"));
  const box = stream.children[0];
  const [row] = finRows(stream);
  const body = row.querySelector(".orch-feed-fin-body");
  const meta = row.querySelector(".orch-feed-fin-meta");
  const bodyWrites = body.textWrites;
  render(); render();
  assert.equal(body.textWrites, bodyWrites, "identical polls do not touch text");
  assert.equal(stream.children[0], box);
  finish(done("t1", "two"));
  assert.equal(stream.children[0], box, "same card");
  assert.equal(finRows(stream)[0], row, "same row node is patched in place");
  assert.equal(body.textContent, "two");
  assert.equal(row.querySelector(".orch-feed-fin-meta"), meta);
  finish(done("t2", "other"));
  assert.equal(finRows(stream).length, 2, "a new thread is a structural change and rebuilds");
});

test("a thread that starts running again leaves the finished list", () => {
  const running = [];
  const { stream, render, finish } = feed({ running });
  finish(done("t1", "one"));
  assert.equal(finRows(stream).length, 1);
  running.push({ id: "t1", thread_id: "t1", title: "T", source: "Native" });
  render();
  assert.equal(finRows(stream).length, 0);
  assert.equal(stream.children[0].querySelectorAll(".orch-feed-run").length, 1);
});

test("the feed is removed when nothing is running or finished, and when another thread is open", () => {
  const { stream, render, finish, setActive } = feed();
  finish(done("t1", "one"));
  const box = stream.children[0];
  setActive("t1");
  render();
  assert.equal(box.removed, true, "hidden when a thread is open");
});

test("source wiring: every completed live turn (incl. stay-in-console) dispatches the finished event with its origin thread", () => {
  const send = section("const originThreadId = String(stayTargetId ||", "fw:orch-turn-ended");
  assert.match(send, /new CustomEvent\("fw:orch-prompt-finished"[\s\S]*?reply: result\.reply[\s\S]*?threadId: originThreadId \|\| result\.thread_id/);
  assert.match(html, /window\.__fwRecordFinishedThread\(\{ threadId: d\.threadId,/);
  assert.ok(html.includes("\r\n"), "CRLF endings preserved");
  assert.equal(html.replace(/\r\n/g, "").includes("\r"), false);
});

test("persisted replies show up after reload without a local cache or partial output", () => {
  const record = { updated_at: new Date().toISOString(), status: "completed", model: "Astra" };
  const reply = { role: "assistant", content: "The final answer" };
  const { render, stream } = feed({ allThreads: [
    { ...record, id: "ready", messages: [reply] },
    { ...record, id: "partial", messages: [{ ...reply, partial: true }] },
    { ...record, id: "waiting", messages: [reply, { role: "user", content: "Next" }] }
  ] });
  render();
  const rows = finRows(stream);
  assert.deepEqual(rows.map(r => r.dataset.threadId), ["ready"]);
  assert.equal(rows[0].querySelector(".orch-feed-fin-body").textContent, reply.content);
  assert.match(rows[0].querySelector(".orch-feed-fin-meta").textContent, /completed · Astra/);
});
