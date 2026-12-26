"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const vm = require("node:vm");
const asset = name => readFileSync("web/assets/" + name, "utf8");
const asModule = text => "data:text/javascript;base64," + Buffer.from(text).toString("base64");
const page = require("./support/web_page.cjs").rawPage();

test("browser history truncates at a complete character and omits the pending prompt", () => {
  const dashboard = require("./support/web_page.cjs").dashboardPage();
  const start = dashboard.indexOf("const historyPayload = submitOpts?.history");
  const end = dashboard.indexOf("window.chatContext?.begin(", start);
  assert.ok(start !== -1 && end > start);
  const prefix = "x".repeat(1399);
  const prompt = prefix + "\u{1F30D} continue";
  const row = (kind, rawMessage) => ({ dataset: { kind, rawMessage }, querySelector: () => null });
  const history = vm.runInNewContext(dashboard.slice(start, end) + "historyPayload", {
    ownsView: () => true, submitOpts: {}, prompt,
    document: { querySelectorAll: () => [
      row("assistant", prefix + "\u{1F30D} handoff"), row("user", prompt),
    ] },
  });
  assert.equal(history.length, 1);
  assert.equal(history[0].role, "assistant");
  assert.equal(history[0].content, prefix);
});

async function setup(id, respond) {
  const nodes = {};
  const calls = [];
  for (const name of ["threadContextActions", "threadClearRestore", "threadClearContext", "threadContextStatus"]) {
    assert.ok(page.includes('id="' + name + '"'));
    nodes[name] = { addEventListener(event, fn) { this[event] = fn; } };
  }
  const actions = await import(asModule(asset("thread_context_actions.js")
    .replace("./generated/v1-routes.js", asModule(asset("generated/v1-routes.js")))));
  const window = {
    __fwActiveChatThreadId: id,
    FWOperatorPanel: { mount() {} },
    document: { getElementById: name => nodes[name] },
    addEventListener(event, fn) { this[event] = fn; },
    confirm() { throw new Error("unexpected confirmation"); },
    async fetch(path, init) {
      const body = JSON.parse(init.body);
      calls.push([init.method, path, body]);
      const data = await respond(body);
      return { ok: !data.error, status: data.error ? 409 : 200, json: async () => data };
    },
  };
  const source = asset("context_lifecycle_panel.js")
    .replace('import("./thread_context_actions.js")', "Promise.resolve(actionsModule)");
  vm.runInNewContext(source, { window, actionsModule: actions, Promise });
  await Promise.resolve();
  return { window, calls, restore: nodes.threadClearRestore, clear: nodes.threadClearContext,
    status: nodes.threadContextStatus, group: nodes.threadContextActions };
}

test("Clear & Restore sends once, locks both controls and verifies the handoff receipt", async () => {
  let finish;
  const ui = await setup("chat_1", () => new Promise(resolve => { finish = resolve; }));
  const pending = ui.restore.click();
  assert.equal(ui.restore.disabled, true);
  assert.equal(ui.clear.disabled, true);
  await ui.clear.click();
  assert.deepEqual(ui.calls, [["POST", "/v1/threads/orbis%3Achat_1/context", { action: "clear_and_restore" }]]);
  finish({ schema_version: 1, thread_key: "orbis:chat_1", action: "clear_and_restore", bookmark_sha256: "a".repeat(64) });
  await pending;
  assert.match(ui.status.textContent, /restored/);
  assert.equal(ui.clear.disabled, false);
  assert.equal(ui.restore.disabled, false);
});

test("Clear Context requires confirmation and T3 receives only a clean action", async () => {
  const ui = await setup("t3:mcp:1", body => ({ schema_version: 1, thread_key: "t3:mcp:1", run_id: "run1", ...body }));
  ui.window.confirm = () => false;
  await ui.clear.click();
  assert.equal(ui.calls.length, 0);
  ui.window.confirm = question => /without restoring/.test(question);
  await ui.clear.click();
  assert.deepEqual(ui.calls, [["POST", "/v1/threads/t3%3Amcp%3A1/context", { action: "clear_context" }]]);
  assert.match(ui.status.textContent, /Fresh turn started/);
});

test("errors and wrong-thread receipts never show success or leave buttons locked", async () => {
  const replies = [{ error: { code: "thread_busy" } }, { schema_version: 1, thread_key: "wrong", action: "clear_and_restore" }];
  const ui = await setup("chat", () => replies.shift());
  for (const expected of [/busy/, /unconfirmed/]) {
    await ui.restore.click();
    assert.match(ui.status.textContent, expected);
    assert.equal(ui.restore.disabled, false);
    assert.equal(ui.clear.disabled, false);
  }
});

test("a late response cannot change feedback for a newly selected thread", async () => {
  let finish;
  const ui = await setup("chat", () => new Promise(resolve => { finish = resolve; }));
  const pending = ui.restore.click();
  ui.window.__fwActiveChatThreadId = "second";
  ui.window["fw:active-thread-changed"]();
  assert.equal(ui.restore.disabled, false);
  finish({ error: { code: "thread_busy" } });
  await pending;
  assert.equal(ui.status.textContent, "");
  ui.window.__fwActiveChatThreadId = "schedule:1";
  ui.window["fw:active-thread-changed"]();
  assert.equal(ui.group.hidden, true);
});

test("delegated thread keys keep literal %3A through one layer of path encoding", async () => {
  const child = "t3:thread:delegated-task:command%3A1";
  const ui = await setup(child, body => ({ schema_version: 1, thread_key: child, run_id: "r", ...body }));
  ui.window.confirm = () => true;
  assert.equal(ui.group.hidden, false);
  await ui.clear.click();
  assert.deepEqual(ui.calls, [["POST", "/v1/threads/t3%3Athread%3Adelegated-task%3Acommand%253A1/context",
    {action: "clear_context"}]]);
  assert.match(ui.status.textContent, /Fresh turn started/);
  ui.window.__fwActiveChatThreadId = child.replace("%3A", "%253A");
  ui.window["fw:active-thread-changed"]();
  assert.equal(ui.group.hidden, true);
});
