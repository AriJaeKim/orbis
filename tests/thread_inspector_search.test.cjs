"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("./support/web_page.cjs").dashboardPage();

function inspector() {
  const renders = [], requests = [], timers = new Map();
  const control = () => ({ style: {}, addEventListener(name, fn) { this[name] = fn; } });
  const searchInput = control(), searchClearBtn = control();
  let id = 0;
  const ctx = {
    searchInput, searchClearBtn, currentThreads: [{title:"old", thread_id:"t"}],
    fetch: () => new Promise((resolve, reject) => requests.push({resolve, reject})),
    renderTree: () => renders.push("tree"),
    renderRagHits: (query, hits, source) => renders.push([query, source]),
    window: {setTimeout(fn) { timers.set(++id, fn); return id; }, clearTimeout(key) { timers.delete(key); }}
  };
  const start = html.indexOf("let ragQuery =");
  vm.runInNewContext(html.slice(start, html.indexOf("function renderRagHits(", start)) +
    html.slice(html.indexOf("function updateThreadSearch(", start), html.indexOf("let menuHistoryDepth", start)), ctx);
  return {
    renders, requests, timers, clear: searchClearBtn.click,
    input(value) { searchInput.value = value; searchInput.input(); },
    fire() {
      assert.equal(timers.size, 1);
      const [[key, fn]] = timers;
      timers.delete(key);
      return fn();
    }
  };
}

for (const outcome of ["success", "failure"]) {
  test("Clear keeps the restored tree after a deferred search " + outcome, async () => {
    const ui = inspector();
    ui.input("old");
    const pending = ui.fire();
    if (outcome === "success") {
      const body = Promise.withResolvers();
      ui.requests[0].resolve({ok:true, json: () => body.promise});
      await new Promise(resolve => setImmediate(resolve));
      ui.clear();
      body.resolve({hits:[{}]});
    } else {
      ui.clear();
      ui.requests[0].reject(new Error("offline"));
    }
    await pending;
    assert.deepEqual(ui.renders, ["tree"]);
    ui.input("again");
    ui.clear();
    assert.equal(ui.timers.size, 0);
  });
}

test("replacement invalidates the old request before debounce and empty input cancels fallback", async () => {
  const ui = inspector();
  ui.input("old");
  const old = ui.fire();
  ui.input("next");
  ui.requests[0].resolve({ok:true, json: async () => ({hits:[{}]})});
  await old;
  assert.deepEqual(ui.renders, []);
  const next = ui.fire();
  ui.requests[1].resolve({ok:false});
  await next;
  assert.deepEqual(ui.renders, [["next","Local filter"]]);
  ui.input("old");
  const last = ui.fire();
  ui.input(" ");
  ui.requests[2].reject(new Error("offline"));
  await last;
  assert.deepEqual(ui.renders, [["next","Local filter"],"tree"]);
  assert.equal(ui.timers.size, 0);
});

test("Agents Scheduled matches tagged titles, fallback names and schedule metadata", () => {
  const start = html.indexOf("function isScheduledNode(");
  const matches = vm.runInNewContext("(" + html.slice(start, html.indexOf("function renderSubNode(", start)) + ")");
  for (const node of [{title: "[Sched] Review"}, {name: " [sched] Check"}, {schedule_id: "s"}, {title: "Daily review"}]) {
    assert.equal(matches(node), true);
  }
  assert.equal(matches({title: "Discuss [Sched] filter"}), false);
  assert.equal(matches({title: "Main orchestrator"}), false);
});

test("thread and message timestamps reuse the two local formats", () => {
  let created = 0;
  const start = html.indexOf("let threadClock, threadDay;");
  const ctx = { Intl: { DateTimeFormat: class extends Intl.DateTimeFormat {
    constructor(...args) { super(...args); created++; }
  } } };
  vm.runInNewContext(html.slice(start, html.indexOf("function isScheduledNode(", start)), ctx);
  assert.equal(ctx.fmtTime("invalid"), "");
  assert.equal(ctx.fmtThreadTime({}), "");
  assert.equal(created, 0);
  const today = new Date();
  const clock = d => d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  assert.equal(ctx.fmtThreadTime({ updated_at: today }), clock(today));
  for (const d of [new Date(2001, 0, 1, 0, 5), new Date(2001, 6, 4, 15, 23)]) {
    const day = d.toLocaleDateString([], { month: "short", day: "numeric" });
    assert.equal(ctx.fmtTime(d.toISOString()), clock(d));
    assert.equal(ctx.fmtThreadTime({ created_at: d }), day + " \u00b7 " + clock(d));
  }
  assert.equal(created, 2);
});
