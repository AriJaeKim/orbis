"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const vm = require("node:vm");
const asset = name => readFileSync("web/assets/" + name, "utf8");
const asModule = text => "data:text/javascript;base64," + Buffer.from(text).toString("base64");
const page = require("./support/web_page.cjs").rawPage();
const dashboard = require("./support/web_page.cjs").dashboardPage();

test("browser history truncates at a complete character and omits the pending prompt", () => {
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
    AbortSignal, __fwActiveChatThreadId: id,
    FWOperatorPanel: { mount() {} },
    document: { getElementById: name => nodes[name] },
    addEventListener(event, fn) { this[event] = fn; },
    confirm() { throw new Error("unexpected confirmation"); },
    async fetch(path, init) {
      const body = JSON.parse(init.body);
      calls.push([init.method, path, body]);
      const data = await respond(body, init.signal);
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

async function sendFromOrbit(ui, options) {
  const start = dashboard.indexOf("async function submitComposer(");
  const end = dashboard.indexOf("const onboardingDraft =", start);
  assert.ok(start >= 0 && end > start);
  const noop = () => {};
  const element = { value: "", classList: { add: noop, remove: noop }, setAttribute: noop };
  const rows = [{ dataset: { kind: "assistant", rawMessage: "visible before clear" }, querySelector: noop }];
  const { window } = ui;
  window.fwReplySettings = { projectFor: noop, notify: noop };
  window.__fwEnsureConversationThread = async () => ({ threadId: window.__fwActiveChatThreadId });
  const ctx = vm.createContext({
    window, fetch: window.fetch, AbortController, activePromptAbort: null,
    document: { documentElement: { getAttribute: noop }, querySelectorAll: () => rows },
    $: () => element, state: { attachments: [] }, apiProfiles: new Map(),
    getAskClarify: noop, getDelegationSummary: noop, showToast: noop, openPromptConsoleForSubmission: noop,
    resolveComposerSelection: () => ({ provider: "Auto", model: "Auto", effort: "Auto" }),
  });
  vm.runInContext(dashboard.slice(start, end), ctx);
  const result = await ctx.submitComposer("Continue", options);
  assert.equal(result.ok, true, result.error);
  const [method, path, body] = ui.calls.at(-1);
  assert.equal(method, "POST");
  assert.equal(path, "/v1/prompt");
  return body;
}

for (const action of ["clear_context", "clear_and_restore"]) {
  test("Orbit binds visible history to the native thread after " + action, async () => {
    const active = action === "clear_context" ? "chat_1" : "orbis:chat_1";
    const ui = await setup(active, body => body.action
      ? { schema_version: 1, thread_key: "orbis:chat_1", action, bookmark_sha256: "a".repeat(64) }
      : { ok: true, reply: "done" });
    ui.window.confirm = () => true;
    await (action === "clear_context" ? ui.clear : ui.restore).click();
    assert.deepEqual(ui.calls[0], ["POST", "/v1/threads/orbis%3Achat_1/context", { action }]);
    assert.match(ui.status.textContent, /Context cleared/);
    const body = await sendFromOrbit(ui);
    assert.equal(body.thread_id, "chat_1");
    assert.deepEqual(body.history, [{ role: "assistant", content: "visible before clear" }]);
    assert.equal(body.log_in_thread, undefined);
  });
}

test("Orbit omits history without an active native thread, including explicit history", async () => {
  for (const id of ["", "subs-console", "schedule:1", "t3:mcp:1"]) {
    const ui = await setup(id, () => ({ ok: true, reply: "done" }));
    const body = await sendFromOrbit(ui, id ? undefined : { history: [{ role: "user", content: "old" }] });
    assert.equal(body.thread_id, undefined, id);
    assert.equal(body.history, undefined, id);
  }
  const ui = await setup("chat_2", () => ({ ok: true, reply: "done" }));
  const switched = await sendFromOrbit(ui, { skipEnsureThread: true, targetThreadId: "chat_1" });
  assert.equal(switched.thread_id, undefined);
  assert.equal(switched.history, undefined);
});

test("Orbit drops the previous transcript while an ad-hoc or delegate view is loading", async () => {
  const start = dashboard.indexOf("async function loadThread(");
  const end = dashboard.indexOf("// Only local turns own a trace", start);
  assert.ok(start >= 0 && end > start);
  for (const [id, path] of [["adhoc_pending", "/v1/adhoc/"], ["t3del_pending", "/v1/delegates/"]]) {
    const ui = await setup("chat_1", () => ({ ok: true, reply: "done" }));
    const { window } = ui;
    window.dispatchEvent = event => window[event.type]?.();
    const noop = () => {};
    const requested = Promise.withResolvers(), response = Promise.withResolvers();
    const ctx = vm.createContext({
      window, CustomEvent, AbortController, activeThreadId: "chat_1", MAIN_CONSOLE_ID: "main-console",
      isDockedOrch: false, streamEl: {}, titleEl: null, orchTitleEl: null, srcTagEl: null,
      allThreads: [], setDrawerOpen: noop, renderThreadList: noop,
      findSubagentById: () => ({ execution_role: "worker" }), renderSubagentThreadFallback: () => true,
      loadV1Routes: async () => ({ getDelegatesId: "/v1/delegates/{id}" }),
      fetch(url) { requested.resolve(url); return response.promise; },
    });
    vm.runInContext(require("./chat_thread_selection.cjs")(dashboard) + dashboard.slice(start, end), ctx);
    const loading = ctx.loadThread(id);
    assert.equal(await Promise.race([requested.promise, loading]), path + id);
    assert.equal(window.__fwActiveChatThreadId, id);
    const body = await sendFromOrbit(ui);
    assert.equal(body.thread_id, undefined, id);
    assert.equal(body.history, undefined, id);
    assert.equal(ui.group.hidden, true, id);
    assert.ok(ui.clear.disabled && ui.restore.disabled, id);
    ctx.clearThreadLoad();
    response.resolve({ ok: false, json: async () => null });
    await loading;
  }
});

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
  ui.window.__fwActiveChatThreadId = child.replaceAll("%3A", "%253A");
  ui.window["fw:active-thread-changed"]();
  assert.equal(ui.group.hidden, true);
});

test("a stalled context change unlocks both controls without retrying", async () => {
  const controller = new AbortController();
  const ui = await setup("t3:mcp:1", (_, signal) => new Promise((_, reject) => {
    assert.equal(signal, controller.signal);
    signal.addEventListener("abort", () => reject(signal.reason), { once: true });
  }));
  ui.window.AbortSignal = { timeout(ms) {
    assert.equal(ms, 30_000);
    return controller.signal;
  } };
  const pending = ui.restore.click();
  assert.ok(ui.clear.disabled && ui.restore.disabled);
  controller.abort(new DOMException("Timed out", "TimeoutError"));
  await pending;
  assert.match(ui.status.textContent, /timed out.*may have changed.*before retrying/i);
  assert.equal(ui.clear.disabled, false);
  assert.equal(ui.restore.disabled, false);
  assert.equal(ui.calls.length, 1);
});
