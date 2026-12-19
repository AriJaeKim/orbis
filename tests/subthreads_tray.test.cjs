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
