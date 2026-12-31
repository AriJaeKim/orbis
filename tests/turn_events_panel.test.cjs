"use strict";
const {test} = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

const SCRIPT = "turn_events_panel.js";
const html = require("./support/web_page.cjs").dashboardPage();
const routes = fs.readFileSync("web/assets/generated/v1-routes.js", "utf8");

function node(tag, text) {
  const self = {tag, textContent: text ?? "", children: [], listeners: {}, parent: null,
    append(...items) { for (const item of items) { item.parent = self; self.children.push(item); } },
    remove() { self.parent.children.splice(self.parent.children.indexOf(self), 1); },
    replaceChildren() { self.children.length = 0; },
    addEventListener(type, handler) { self.listeners[type] = handler; }};
  return self;
}

/** Run the panel against a fake operator-panel host. `respond(path)` answers each request. */
async function open(respond) {
  const calls = [], content = node("div");
  let setup, status = "";
  const run = async action => {
    try { status = await action(); } catch (error) { status = "failed: " + error.message; }
  };
  const button = (label, action) => {
    const btn = node("button", label);
    btn.click = action;
    return btn;
  };
  const request = async path => { calls.push(path); return respond(path); };
  const window = {FWOperatorPanel: {el: node, button, request, mount: (id, fn) => {
    assert.equal(id, "turnEventsPanel");
    setup = fn;
  }}};
  const source = fs.readFileSync("web/assets/" + SCRIPT, "utf8")
    .replace('import("./generated/v1-routes.js")', "Promise.resolve(routes)");
  vm.runInNewContext(source, {window, URLSearchParams, Number, Array, Error, String,
    routes: {V1_ROUTES: {getTurnsEvents: "/v1/turns/events", getTurnsSettlement: "/v1/turns/settlement"}}});
  const refresh = await setup(content, run);
  const [form, settlement, summary, rows, next] = content.children;
  return {calls, refresh, form, settlement, summary, rows, next, input: form.children[0].children[0],
    status: () => status,
    text: () => rows.children.map(row => row.textContent)};
}

const event = (seq, kind, extra = {}) => ({seq, thread_id: "thr_1", prompt_id: "p_" + seq, kind,
  payload: null, created_at: "2026-12-18T00:00:0" + (seq % 10) + "Z", ...extra});

test("the page mounts the panel and the generated route exists", () => {
  assert.ok(html.includes('id="turnEventsPanel"'));
  assert.ok(html.includes('src="/assets/' + SCRIPT + '"'));
  assert.ok(routes.includes('getTurnsEvents: "/v1/turns/events"'));
});

test("pages forward from the cursor and shows codes without inventing a quota reading", async () => {
  const pages = [
    {events: [event(1, "accepted"), event(2, "failed", {payload: {error: "provider_error"}})],
      next_after_seq: 2, has_more: true},
    {events: [event(3, "continuation_halted", {prompt_id: null, thread_id: null,
      payload: {reason: "quota_cap", provider: "codex", quota_pct: null, consecutive_restarts: 2}})],
      next_after_seq: 3, has_more: false},
    {events: [], next_after_seq: 3, has_more: false},
  ];
  const panel = await open(() => pages.shift());
  await panel.refresh();
  assert.deepEqual(panel.calls, ["/v1/turns/events?after_seq=0&limit=100"]);
  assert.equal(panel.next.disabled, false);
  assert.match(panel.summary.textContent, /sequence 2\. More events are stored\./);
  assert.equal(panel.text()[1], "2 · 2026-12-18T00:00:02Z · failed · thr_1 · p_2 · provider_error");

  await panel.next.click();
  assert.equal(panel.calls[1], "/v1/turns/events?after_seq=2&limit=100");
  assert.equal(panel.text()[2],
    "3 · 2026-12-18T00:00:03Z · continuation_halted · no thread · quota_cap · codex · quota unknown · restart 2");
  assert.equal(panel.next.disabled, true);

  await panel.refresh();
  assert.equal(panel.calls[2], "/v1/turns/events?after_seq=3&limit=100");
  assert.equal(panel.text().length, 3);
  assert.match(panel.summary.textContent, /sequence 3\. No newer events\./);
});

test("a thread filter restarts the cursor and an empty journal says so", async () => {
  const panel = await open(path => {
    if (path.startsWith("/v1/turns/settlement")) {
      return {state: "settled", dependencies: [], waiting_runtime_requests: [], truncated: false};
    }
    return path.includes("thread_id=thr_2")
      ? {events: [event(7, "running", {thread_id: "thr_2"})], next_after_seq: 7, has_more: false}
      : {events: [], next_after_seq: 0, has_more: false};
  });
  await panel.refresh();
  assert.equal(panel.summary.textContent, "No turn events recorded.");
  panel.input.value = " thr_2 ";
  let prevented = false;
  panel.form.listeners.submit({preventDefault() { prevented = true; }});
  await new Promise(resolve => setImmediate(resolve));
  assert.ok(prevented);
  assert.equal(panel.calls[1], "/v1/turns/settlement?thread_id=thr_2");
  assert.equal(panel.calls[2], "/v1/turns/events?after_seq=0&limit=100&thread_id=thr_2");
  assert.equal(panel.settlement.textContent, "Settlement: Settled · 0 open dependencies · 0 waiting requests");
  assert.deepEqual(panel.text(), ["7 · 2026-12-18T00:00:07Z · running · thr_2 · p_7"]);
});

test("MCP thread filters use the same literal ID in both requests", async () => {
  const panel = await open(path => path.includes("settlement")
    ? {state: "settled", dependencies: [], waiting_runtime_requests: [], truncated: false}
    : {events: [], next_after_seq: 0, has_more: false});
  const submit = async id => {
    panel.input.value = id;
    panel.form.listeners.submit({preventDefault() {}});
    await new Promise(resolve => setImmediate(resolve));
  };
  await submit("mcp:launch:a.b-c_d");
  assert.deepEqual(panel.calls, [
    "/v1/turns/settlement?thread_id=mcp:launch:a.b-c_d",
    "/v1/turns/events?after_seq=0&limit=100&thread_id=mcp:launch:a.b-c_d",
  ]);
  await submit("abc&limit=5");
  assert.equal(panel.status(), "failed: Invalid thread ID");
  assert.equal(panel.calls.length, 2);
});

test("truncated settlement does not present open dependency count as exact", async () => {
  const panel = await open(path => {
    if (path.startsWith("/v1/turns/settlement")) {
      return {
        state: "waiting_for_dependencies",
        dependencies: [{status: "pending"}, {status: "delivered"}, {status: "consumed"}],
        waiting_runtime_requests: ["req_1"],
        truncated: true,
      };
    }
    return {events: [], next_after_seq: 0, has_more: false};
  });
  panel.input.value = "thr_big";
  panel.form.listeners.submit({preventDefault() {}});
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(
    panel.settlement.textContent,
    "Settlement: Waiting for dependencies · 2+ open dependencies · 1 waiting requests · list truncated",
  );
});

test("a malformed or backwards page is refused and keeps the cursor", async () => {
  const pages = [{events: [event(5, "running")], next_after_seq: 5, has_more: true},
    {events: [event(1, "running")], next_after_seq: 1, has_more: false}, {events: "x", next_after_seq: 9}];
  const panel = await open(() => pages.shift());
  await panel.refresh();
  await panel.next.click();
  assert.equal(panel.status(), "failed: Invalid turn event page");
  await panel.next.click();
  assert.equal(panel.status(), "failed: Invalid turn event page");
  assert.equal(panel.text().length, 1);
  assert.equal(panel.calls[2], "/v1/turns/events?after_seq=5&limit=100");
});
