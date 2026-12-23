"use strict";
const test = require("node:test");
require("../web/assets/schedule-run.js");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require.resolve("../web/index.html"), "utf8");
const slice = (a, b) => html.slice(html.indexOf(a), html.indexOf(b, html.indexOf(a)));

test("schedule lateness is shown only when a run fired after its scheduled time", () => {
  const { lateness } = globalThis.ScheduleRun;
  const due = Date.UTC(2026, 11, 20, 9);
  const after = (ms) => lateness({ scheduled_for_ms: due, fired_at_ms: due + ms });
  assert.equal(after(400), "fired on time");
  assert.equal(after(42_000), "fired 42s late");
  assert.equal(after(185_000), "fired 3m 5s late");
  assert.equal(after(7_440_000), "fired 2h 4m late");
  assert.equal(after(93_600_000), "fired 1d 2h late");
  assert.equal(after(0), "", "manual runs record identical times");
  assert.equal(after(-5_000), "");
  assert.equal(lateness({ fired_at_ms: due }), "");
  assert.equal(lateness({ scheduled_for_ms: due }), "");
  assert.equal(after(Infinity), "");
});

test("schedule history rows carry the fire lateness", () => {
  const el = (tag) => ({ tag, dataset: {}, style: {}, children: [], append(...n) { this.children.push(...n); },
    appendChild(n) { this.children.push(n); }, replaceChildren(...n) { this.children = n; } });
  const stream = el("div");
  const render = vm.runInNewContext(
    slice("function scheduleActivity(", "function collectScheduledItems(")
      + slice("function renderScheduleHistory(", "function collectSubagentEntries(") + ";renderScheduleHistory",
    { document: { createElement: el }, window: { ScheduleRun: globalThis.ScheduleRun }, reattachWorkingTurn() {} });
  render(stream, { run_history: [{ run_number: 1, status: "ok", scheduled_for_ms: 1000, fired_at_ms: 91_000 }] });
  assert.match(stream.children[0].children[0].textContent, /^Run #1 · ok · .* · fired 1m 30s late$/);
});

test("Timeline delegate cards count elapsed time from started_at, not queue time", () => {
  const NOW = Date.parse("2026-12-20T10:00:00Z");
  const el = () => ({ children: [], className: "", textContent: "", dataset: {},
    append(...n) { this.children.push(...n); }, appendChild(n) { this.children.push(n); },
    setAttribute() {}, addEventListener() {} });
  const render = vm.runInNewContext(
    slice("/* Execution start of a delegate;", "function buildCollapsibleRow(") + ";renderInlineTimelineInto", {
      document: { createElement: el }, window: {}, Date: class extends Date { static now() { return NOW; } },
      makeSvg: el, delegateTitle: (rec) => rec.id, formatDurationShort: (ms) => ms / 1000 + "s",
    });
  const label = (rec) => {
    const cards = [];
    const host = { children: [], firstChild: null, querySelectorAll: () => [], insertBefore: (n) => cards.push(n) };
    render(host, { done: false }, { subs: [{ id: "d1", status: "running", ...rec }] });
    return cards[0].children[1].children[0].textContent;
  };
  const queued = NOW - 600_000;
  assert.equal(label({ created_at_ms: queued, started_at: "2026-12-20T09:59:21Z" }), "Working 39s");
  assert.equal(label({ created_at_ms: queued, started_at_ms: NOW - 5000 }), "Working 5s");
  assert.equal(label({ created_at_ms: queued }), "Working 600s");
  assert.equal(label({ created_at_ms: queued, started_at: "not a date" }), "Working 600s");
  assert.equal(label({ created_at: "2026-12-20T09:59:00Z" }), "Working 60s");
  assert.equal(label({}), "Working live");
});
