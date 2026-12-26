const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const read = path => readFileSync(join(__dirname, "../web", path), "utf8");

function load(t) {
  const dom = new JSDOM("<main></main>", { runScripts: "outside-only", url: "http://localhost/" });
  t.after(() => dom.window.close());
  dom.window.eval(read("assets/thread_transcript.js"));
  dom.window.eval(read("assets/subthreads_tray.js"));
  return { win: dom.window, stream: dom.window.document.querySelector("main") };
}
const describe = d => d.status === "running"
  ? { label: "Running", tone: "accent", running: true }
  : { label: "Completed", tone: "ok", running: false };
const agents = n => Array.from({ length: n }, (_, i) => ({
  id: "s" + i, title: "Task " + i, model: i % 2 ? "sol" : "terra",
  status: i < 2 ? "running" : "completed", started_at: "2026-12-15T10:00:00Z",
  completed_at: i < 2 ? null : "2026-12-15T10:01:00Z", child_thread_id: "c" + i,
}));

test("tray groups running and completed children, counts them and starts collapsed", t => {
  const { win, stream } = load(t);
  const opened = [];
  const T = win.fwSubthreadsTray;
  const el = T.render(stream, "t3:p", agents(4), { describe, open: d => () => opened.push(d.id) });
  stream.replaceChildren();
  T.mount(stream, el);
  assert.equal(stream.firstChild, el);
  assert.equal(el.querySelector(".fw-subthreads-count").textContent, "4");
  assert.equal(el.querySelector(".fw-subthreads-running").textContent, "2 running");
  assert.equal(el.querySelector(".fw-subthreads-body").hidden, true);
  assert.equal(el.querySelectorAll(".fw-subthreads-row").length, 0);
  el.querySelector(".fw-subthreads-toggle").click();
  assert.equal(el.querySelectorAll(".fw-subthreads-row").length, 4);
  const heads = [...el.querySelectorAll(".fw-subthreads-group-head")].map(h => h.textContent);
  assert.deepEqual(heads, ["Running (2)", "Completed (2)"]);
  // Few rows: no filter box.
  assert.equal(el.querySelector(".fw-subthreads-filter").hidden, true);
  assert.equal(el.querySelector(".fw-subthreads-body").hidden, false);
  assert.equal(win.localStorage.getItem("fw_subthreads_tray_open_v1"), "1");
  el.querySelectorAll(".fw-subthreads-row")[3].click();
  assert.deepEqual(opened, ["s3"]);
  // Running rows carry the shared clock attribute so the stream tick advances them.
  assert.ok(el.querySelector(".fw-subthreads-row .fw-chat-subagent-elapsed[data-started-ms]"));
  // Inline cards are untouched by the tray.
  assert.equal(stream.querySelectorAll(".fw-chat-subagent-card").length, 0);
});

test("idle children group under Idle and are not counted as running", t => {
  const { win, stream } = load(t);
  const T = win.fwSubthreadsTray;
  const withIdle = d => d.status === "idle"
    ? { label: "Idle", tone: "amber", running: false, idle: true } : describe(d);
  const list = agents(3).concat({ id: "i0", title: "Waiting task", status: "idle", child_thread_id: "ci" });
  const el = T.render(stream, "t3:p", list, { describe: withIdle, open: () => () => {} });
  T.mount(stream, el);
  el.querySelector(".fw-subthreads-toggle").click();
  assert.equal(el.querySelector(".fw-subthreads-count").textContent, "4");
  assert.equal(el.querySelector(".fw-subthreads-running").textContent, "2 running");
  const heads = [...el.querySelectorAll(".fw-subthreads-group-head")].map(h => h.textContent);
  assert.deepEqual(heads, ["Running (2)", "Idle (1)", "Completed (1)"]);
});

test("tray filters long lists, reports truncation and is reused across refreshes", t => {
  const { win, stream } = load(t);
  const T = win.fwSubthreadsTray;
  const list = agents(T.FILTER_MIN_ROWS + 2);
  const el = T.render(stream, "t3:p", list, { describe, open: () => () => {}, total: 140, truncated: true });
  T.mount(stream, el);
  el.querySelector(".fw-subthreads-toggle").click();
  const search = el.querySelector(".fw-subthreads-filter");
  assert.equal(search.hidden, false);
  assert.equal(el.querySelector(".fw-subthreads-count").textContent, "140");
  assert.match(el.querySelector(".fw-subthreads-note").textContent, /newest 10 of 140/);
  search.value = "task 9";
  search.dispatchEvent(new win.Event("input"));
  assert.equal(el.querySelectorAll(".fw-subthreads-row").length, 1);
  // Same thread: same element and the filter text survives a poll.
  const again = T.render(stream, "t3:p", list, { describe, open: () => () => {} });
  assert.equal(again, el);
  assert.equal(el.querySelectorAll(".fw-subthreads-row").length, 1);
  // Another thread gets a fresh tray; an empty list hides it.
  const other = T.render(stream, "t3:q", [], { describe });
  assert.notEqual(other, el);
  assert.equal(other.hidden, true);
});

test("live upsert adds a new child to the current thread's tray only", t => {
  const { win, stream } = load(t);
  const T = win.fwSubthreadsTray;
  T.mount(stream, T.render(stream, "chat", agents(3), { describe, open: () => () => {} }));
  assert.equal(T.upsert(stream, "other", { id: "x", status: "running" }, { describe }), false);
  assert.equal(T.upsert(stream, "chat", { id: "x", title: "New", status: "running" }, { describe }), true);
  const el = stream.querySelector(".fw-subthreads-tray");
  assert.equal(el.querySelector(".fw-subthreads-count").textContent, "4");
  assert.equal(el.querySelector(".fw-subthreads-running").textContent, "3 running");
  // Updating an existing child does not change the count.
  T.upsert(stream, "chat", { id: "x", title: "New", status: "completed" }, { describe });
  assert.equal(el.querySelector(".fw-subthreads-count").textContent, "4");
  assert.equal(el.querySelector(".fw-subthreads-running").textContent, "2 running");
});

for (const status of ["running", "completed"]) {
  test("a genuinely new " + status + " worker leaves the pre-existing off-list runner counted", t => {
    const { win, stream } = load(t);
    const tray = win.fwSubthreadsTray;
    const at = Date.parse("2026-12-27T01:00:00Z");
    win.Date.now = () => at;
    const loaded = agents(120).map(agent => ({ ...agent, status: "running" }));
    const el = tray.render(stream, "chat", loaded, { describe, total: 122, running: 121, next: "older" });
    tray.mount(stream, el);
    const counts = () => [el.querySelector(".fw-subthreads-count").textContent, el.querySelector(".fw-subthreads-running").textContent];
    assert.deepEqual(counts(), ["122", "121 running"]);
    win.Date.now = () => at + 3000;
    const spawned = { id: "new", status, created_at: new Date(at + 1000).toISOString() };
    tray.upsert(stream, "chat", spawned, { describe });
    tray.upsert(stream, "chat", spawned, { describe });
    assert.deepEqual(counts(), ["123", status === "running" ? "122 running" : "121 running"]);
    tray.upsert(stream, "chat", { ...spawned, status: "completed" }, { describe });
    assert.deepEqual(counts(), ["123", "121 running"]);
    tray.upsert(stream, "chat", { id: "older", status: "completed", started_at: new Date(at - 1000).toISOString() }, { describe });
    assert.deepEqual(counts(), ["123", "120 running"]);
  });
}

for (const reread of [false, true]) {
  test("a later live event cannot double-count a worker included in " + (reread ? "reread" : "initial") + " history", async t => {
    const { historyFixture, tick, response } = require("./support/web_telemetry.cjs");
    const { win, requests, message, gap, cards, find } = await historyFixture(t);
    const at = Date.parse("2026-12-27T01:00:00Z");
    win.Date.now = () => at;
    const loading = win.loadThread("next");
    if (reread) {
      gap();
      requests[0].resolve(response({ thread: { id: "next" }, messages: [message] }));
      await tick();
    }
    win.Date.now = () => at + 2000;
    requests.at(-1).resolve(response({ thread: { id: "next" }, messages: [message],
      delegates: [{ id: "existing", state: "running" }], subthread_total: 4, subthread_running: 2 }));
    await loading;
    win.__fwOnDelegateEvents([{ task_id: "included" }]);
    await tick();
    cards[0].resolve(response({ delegate: { id: "included", parent_thread_id: "next", state: "running",
      started_at: new Date(at + 1000).toISOString() } }));
    await tick();
    assert.equal(find(".fw-subthreads-count").textContent, "4");
    assert.equal(find(".fw-subthreads-running").textContent, "2 running");
    assert.ok(find('.fw-chat-subagent-card[data-subagent-id="included"]'));
  });
}

test("a worker born during pagination and counted in that response is counted only once", async t => {
  const { win, stream } = load(t);
  const tray = win.fwSubthreadsTray, at = Date.parse("2026-12-27T01:00:00Z");
  win.Date.now = () => at;
  const loaded = agents(120).map(agent => ({ ...agent, status: "running" }));
  const page = Promise.withResolvers();
  const el = tray.render(stream, "chat", loaded, { describe, total: 122, running: 121, next: "older",
    older: () => page.promise });
  tray.mount(stream, el);
  el.querySelector(".fw-subthreads-toggle").click();
  win.Date.now = () => at + 1000;
  el.querySelector(".fw-subthreads-more").click();
  const counted = { id: "counted", status: "running", started_at: new Date(at + 2000).toISOString() };
  win.Date.now = () => at + 3000;
  page.resolve({ agents: [], total: 123, running: 122 });
  await new Promise(resolve => setImmediate(resolve));
  const counts = () => [el.querySelector(".fw-subthreads-count").textContent, el.querySelector(".fw-subthreads-running").textContent];
  assert.deepEqual(counts(), ["123", "122 running"]);
  win.Date.now = () => at + 5000;
  tray.upsert(stream, "chat", counted, { describe });
  assert.deepEqual(counts(), ["123", "122 running"]);
  tray.upsert(stream, "chat", { ...counted, status: "completed" }, { describe });
  assert.deepEqual(counts(), ["123", "121 running"]);
  tray.upsert(stream, "chat", { id: "later", status: "running", started_at: new Date(at + 4000).toISOString() }, { describe });
  assert.deepEqual(counts(), ["124", "122 running"]);
});

test("fresh older-page counts include workers born since the first snapshot", async t => {
  const { win, stream } = load(t);
  const tray = win.fwSubthreadsTray, at = Date.parse("2026-12-27T01:00:00Z");
  win.Date.now = () => at;
  const el = tray.render(stream, "chat", agents(1), { describe, total: 4, running: 1, next: "older",
    older: async () => ({ agents: [], total: 5, running: 2 }) });
  tray.mount(stream, el);
  win.Date.now = () => at + 2000;
  el.querySelector(".fw-subthreads-toggle").click();
  el.querySelector(".fw-subthreads-more").click();
  await new Promise(resolve => setImmediate(resolve));
  tray.upsert(stream, "chat", { id: "included", status: "running", started_at: new Date(at + 1000).toISOString() }, { describe });
  assert.equal(el.querySelector(".fw-subthreads-count").textContent, "5");
  assert.equal(el.querySelector(".fw-subthreads-running").textContent, "2 running");
});

test("live upsert creates and mounts a tray on a stream with no tray yet", t => {
  const { win, stream } = load(t);
  const T = win.fwSubthreadsTray;
  assert.equal(T.upsert(stream, "fresh", { id: "d1", title: "First", status: "running" }, { describe }), true);
  const el = stream.querySelector(".fw-subthreads-tray");
  assert.ok(el);
  assert.equal(el.hidden, false);
  assert.equal(el.dataset.threadId, "fresh");
  assert.equal(el.querySelector(".fw-subthreads-count").textContent, "1");
  assert.equal(el.querySelector(".fw-subthreads-running").textContent, "1 running");
  // Subsequent mismatched thread id is still rejected.
  assert.equal(T.upsert(stream, "other", { id: "d2", status: "running" }, { describe }), false);
});

test("expanded refresh reuses rows, updates callbacks and follows backend order and status", t => {
  const { win, stream } = load(t);
  const T = win.fwSubthreadsTray;
  const opened = [];
  const opts = { describe, open: agent => () => opened.push(agent.child_thread_id) };
  const list = agents(5);
  const el = T.render(stream, "chat", list, opts);
  T.mount(stream, el);
  const row = id => el.querySelector('[data-subagent-id="' + id + '"]');
  el.querySelector(".fw-subthreads-toggle").click();
  const first = row("s0"), second = row("s1"), finished = row("s3");
  second.focus();
  let descriptions = 0;
  const changed = { ...list[0], title: "Revised", child_thread_id: "new-child", model: "current" };
  const patched = { ...opts, describe(d) { descriptions++; return describe(d); } };
  T.render(stream, "chat", list, patched);
  descriptions = 0;
  T.upsert(stream, "chat", changed, patched);
  assert.equal(descriptions, 1, "an event should describe only the changed child");
  assert.equal(row("s0"), first);
  assert.equal(row("s1"), second);
  assert.equal(win.document.activeElement, second);
  assert.equal(first.querySelector(".fw-subthreads-title").textContent, "Revised");
  assert.match(first.querySelector(".fw-subthreads-meta").textContent, /current/);
  first.click();
  assert.deepEqual(opened, ["new-child"]);
  T.upsert(stream, "chat", { ...changed, status: "completed" }, patched);
  assert.equal(el.querySelector(".fw-subthreads-running").textContent, "1 running");
  assert.equal(first.querySelector("[data-started-ms]"), null);
  assert.equal(first.closest(".fw-subthreads-group").firstChild.textContent, "Completed (4)");
  T.render(stream, "chat", [list[3], list[1], list[0]], { describe });
  assert.equal(row("s3"), finished);
  assert.equal(row("s2"), null);
  assert.deepEqual([...el.querySelectorAll(".fw-subthreads-row")].map(n => n.dataset.subagentId), ["s1", "s0", "s3"]);
  assert.equal(first.disabled, true);
  first.click();
  assert.deepEqual(opened, ["new-child"]);
});

test("dropping a preceding row and remounting a reordered list preserve keyboard focus", t => {
  const { win, stream } = load(t);
  const T = win.fwSubthreadsTray, list = agents(5), opts = { describe, open: () => () => {} };
  const el = T.render(stream, "chat", list, opts);
  T.mount(stream, el);
  el.querySelector(".fw-subthreads-toggle").click();
  const focused = el.querySelector('[data-subagent-id="s3"]');
  focused.focus();
  T.render(stream, "chat", list.filter(item => item.id !== "s2"), opts);
  assert.equal(win.document.activeElement, focused);
  const tray = T.render(stream, "chat", [list[4], list[3]], opts);
  stream.replaceChildren();
  T.mount(stream, tray);
  assert.equal(win.document.activeElement, focused);
  T.mount(stream, T.render(stream, "chat", [list[4]], opts));
  assert.notEqual(win.document.activeElement, focused);
});

test("collapsed updates stay current across filters, group changes, reopen and removals", t => {
  const { win, stream } = load(t);
  const T = win.fwSubthreadsTray;
  const list = agents(10);
  const opts = { describe, open: () => () => {} };
  const el = T.render(stream, "chat", list, opts);
  T.mount(stream, el);
  const toggle = () => el.querySelector(".fw-subthreads-toggle").click();
  const rows = () => [...el.querySelectorAll(".fw-subthreads-row")].map(n => n.dataset.subagentId);
  toggle();
  const filter = el.querySelector(".fw-subthreads-filter");
  filter.value = "match";
  filter.dispatchEvent(new win.Event("input"));
  assert.deepEqual(rows(), []);
  T.upsert(stream, "chat", { ...list[9], title: "Match" }, opts);
  assert.deepEqual(rows(), ["s9"]);
  toggle();
  assert.deepEqual(rows(), []);
  T.upsert(stream, "chat", { ...list[9], title: "Gone", status: "running" }, opts);
  T.upsert(stream, "chat", { ...list[4], title: "Match" }, opts);
  assert.equal(el.querySelector(".fw-subthreads-running").textContent, "3 running");
  toggle();
  assert.deepEqual(rows(), ["s4"]);
  toggle();
  T.render(stream, "chat", list.slice(1, 3), opts);
  toggle();
  assert.deepEqual(rows(), ["s1", "s2"]);
  assert.equal(el.querySelector(".fw-subthreads-running").textContent, "1 running");
});

test("older subthreads load a page at a time and survive a refresh", async t => {
  const { win, stream } = load(t);
  const T = win.fwSubthreadsTray, cursors = [];
  const older = async cursor => {
    cursors.push(cursor);
    if (cursors.length === 1) throw new Error("offline");
    return { agents: agents(6).slice(4), next: null };
  };
  // Five are running in total, but this page lists only two of them.
  const opts = { describe, open: () => () => {}, total: 9333, running: 5, next: "c1", older };
  const el = T.render(stream, "t3:p", agents(4), opts);
  T.mount(stream, el);
  el.querySelector(".fw-subthreads-toggle").click();
  const more = el.querySelector(".fw-subthreads-more");
  const settle = () => new Promise(resolve => setImmediate(resolve));
  assert.equal(el.querySelector(".fw-subthreads-count").textContent, "9333");
  assert.equal(el.querySelector(".fw-subthreads-running").textContent, "5 running");
  assert.match(el.querySelector(".fw-subthreads-note").textContent, /newest 4 of 9333/);
  more.click();
  assert.equal(more.disabled, true);
  more.click(); // ignored while loading
  await settle();
  assert.match(more.textContent, /Retry/);
  assert.equal(more.disabled, false);
  more.click();
  await settle();
  assert.deepEqual(cursors, ["c1", "c1"]);
  assert.equal(el.querySelectorAll(".fw-subthreads-row").length, 6);
  assert.equal(more.hidden, true);
  // A poll returns the first page again. The pages already read stay listed.
  T.render(stream, "t3:p", agents(4), opts);
  assert.equal(el.querySelectorAll(".fw-subthreads-row").length, 6);
  assert.equal(more.hidden, true);
});

test("running children found on an older page are not counted twice", async t => {
  const { win, stream } = load(t);
  const [a, b, c, d] = agents(4).map(agent => ({ ...agent, status: "running" }));
  const opts = { describe, open: () => () => {}, total: 5, running: 4, next: "c1",
    older: async () => ({ agents: [c, d], next: null }) };
  const el = win.fwSubthreadsTray.render(stream, "t3:p", [a, b], opts);
  win.fwSubthreadsTray.mount(stream, el);
  el.querySelector(".fw-subthreads-toggle").click();
  const running = () => el.querySelector(".fw-subthreads-running").textContent;
  assert.equal(running(), "4 running");
  el.querySelector(".fw-subthreads-more").click();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(el.querySelectorAll(".fw-subthreads-row").length, 4);
  assert.equal(running(), "4 running");
});
