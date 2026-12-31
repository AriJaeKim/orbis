const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { readFileSync } = require("node:fs");
const { bundle } = require("./support/web_page.cjs");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const { section } = require("./steer_queue_fixture.cjs");

function offlineChat(t) {
  const { window } = new JSDOM('<div id="orchStream"></div><input id="composerEnv" value="local">', {
    url: "https://dashboard.invalid"
  });
  t.after(() => window.close());
  const { document, localStorage, navigator } = window;
  const stream = document.getElementById("orchStream");
  const state = { mode: "default", askClarifyByMode: { default: false }, attachments: [] };
  const requests = [], dispatches = [];
  const noop = () => {};
  window.__fwActiveChatThreadId = "chat";
  window.__fwTailscaleOffline = true;
  window.fwReplySettings = { projectFor: noop, notify: noop };
  const ctx = vm.createContext({
    window, document, localStorage, navigator, state, stream, AbortController, CustomEvent: window.CustomEvent,
    TRACE_COPY_FEEDBACK_MS: 1000, COPY_FEEDBACK_DURATION_MS: 1000, setTimeout: window.setTimeout.bind(window),
    $: id => document.getElementById(id) || document.createElement("div"),
    ORCH_PAGE: { streamLimit: 100 }, isOrchVisible: () => false, createReplyActivityDetails: noop,
    offlineStageCtl: null, mountStageInBubble: () => ({ refresh: noop, destroy: noop }),
    makeSvg: () => document.createElement("i"), PromptTraceStore: { setPendingConnection: noop },
    confirm: () => true, jumpToLatest: noop, showToast: noop, afterSendPaint: noop,
    inline: document.createElement("textarea"), draft: document.createElement("textarea"),
    getDelegationSummary: noop, setOrchSendRunning: noop, setStatus: noop,
    fwResolvedRouteLabel: noop, activePromptAbort: null, apiProfiles: new Map(), autoDefaults: { Auto: "Auto" },
    fetch: async (url, init) => {
      const body = JSON.parse(init.body);
      requests.push(body);
      if (body.prompt === "lost") throw Error("connection lost");
      return Response.json({ ok: true, reply: "reply to " + body.prompt,
        message_id: body.prompt === "B" ? "answer-B" : undefined });
    }
  });
  vm.runInContext(
    section("function fwCopyTextToClipboard(", "const boundEngCopyBtns =") +
    section("function getAskClarify()", "function setAskClarify(") +
    section("function resolveComposerSelection()", "const DELEGATION_MODES") +
    section("window.__fwComposerSnapshot =", "window.__fwHasComposerAttachments =") +
    section("function createChatEntry(", "function setStatus(label, tone,") +
    section("function selectedDestination()", "window.__fwOrchIsRunning =") +
    section("async function submitComposer(", "const onboardingDraft =") +
    section("const offlineQueue = [];", "window.__fwFlushOfflinePrompts ="), ctx);
  const dispatch = window.__fwOrchDispatchPrompt;
  window.__fwOrchDispatchPrompt = (message, opts) => {
    dispatches.push(message);
    return dispatch(message, opts);
  };
  async function reconnect() {
    window.__fwTailscaleOffline = false;
    await ctx.flushOfflineQueue();
  }
  async function click(label) {
    const button = [...stream.querySelectorAll("button")].find(btn => btn.textContent === label);
    assert.ok(button, label);
    button.click();
    await new Promise(resolve => setImmediate(resolve));
  }
  return { window, state, requests, dispatches, reconnect, click,
    queue: window.__fwQueueOfflinePrompt, pending: window.__fwPendingOfflinePrompts };
}

for (const setting of ["Save to Backlog", "Clarify"]) {
  for (const enabled of [true, false]) {
    test(`changing ${setting} from ${enabled} blocks reconnect and Retry until restored`, async t => {
      const { window, state, requests, dispatches, reconnect, click, queue, pending } = offlineChat(t);
      function toggle(value) {
        if (setting === "Save to Backlog") window.__fwSaveBacklogOn = value;
        else state.askClarifyByMode.default = value;
      }
      toggle(enabled);
      const item = queue("original");
      toggle(!enabled);
      await reconnect();
      assert.deepEqual(dispatches, []);
      assert.match(item.failed, /routing/);
      await click("Retry");
      assert.deepEqual(dispatches, []);
      assert.equal(pending[0], item);
      toggle(enabled);
      await click("Retry");
      assert.deepEqual(dispatches, ["original"]);
      assert.equal(pending.length, 0, item.failed);
      assert.equal(requests.length, 1);
      assert.equal(requests[0].prompt_id, item.id);
      assert.equal(requests[0].clarify, setting === "Clarify" && enabled);
      assert.equal(!!requests[0].save_to_backlog, setting === "Save to Backlog" && enabled);
    });
  }
}

for (const cancel of [false, true]) {
  test(`the first prompt excludes itself and a ${cancel ? "canceled" : "pending"} second prompt from history`, async t => {
    const { window, queue, requests, reconnect, pending } = offlineChat(t);
    window.__fwOrchAddEntry("assistant", "Assistant", "earlier reply");
    queue("A");
    const second = queue("B");
    if (cancel) second.entry.row.querySelector(".fw-pending-conn-cancel").click();
    await reconnect();
    assert.deepEqual(requests.map(r => r.prompt), cancel ? ["A"] : ["A", "B"]);
    assert.equal(pending.length, 0);
    const prior = [{ role: "assistant", content: "earlier reply" }];
    assert.deepEqual(requests[0].history, prior);
    if (!cancel) {
      assert.deepEqual(requests[1].history, [...prior, { role: "user", content: "A" },
        { role: "assistant", content: "reply to A" }]);
    }
  });
}

test("removing an unacknowledged prompt keeps it out of the next request", async t => {
  const { queue, reconnect, click, requests, pending } = offlineChat(t);
  queue("A");
  const lost = queue("lost");
  await reconnect();
  assert.equal(pending[0], lost);
  assert.match(lost.failed, /connection lost/);
  await click("Remove from queue");
  assert.equal(pending.length, 0);
  queue("next");
  await reconnect();
  assert.deepEqual(requests.map(r => r.prompt), ["A", "lost", "next"]);
  assert.deepEqual(requests[2].history, [
    { role: "user", content: "A" }, { role: "assistant", content: "reply to A" }
  ]);
});

function startEffortSave(window) {
  const save = Promise.withResolvers();
  const thread = { id: "chat", provider: "codex", model: "gpt", effort: "low" };
  window.__fwAllThreads = [thread];
  window.FW_MODEL_CATALOG = { Codex: ["gpt"] };
  window.document.body.insertAdjacentHTML("afterbegin", '<div id="chatsActiveTitle"></div>');
  const source = readFileSync("web/assets/thread_main_model.js", "utf8")
    .replaceAll('import("./generated/v1-routes.js")', "Promise.resolve(routes)");
  vm.runInNewContext(source, {
    window, document: window.document, Option: window.Option, routes: { v1Route: () => "/v1/threads/chat" },
    fetch: () => save.promise
  });
  window.fwThreadMainModel.show(thread);
  const saving = window.fwThreadMainModel.saveEffort("High");
  return () => {
    save.resolve(Response.json({ thread: { ...thread, effort: "high" } }));
    return saving;
  };
}

for (const setting of ["Backlog", "Clarify", "Ad-Hoc", "project", "delegation"]) {
  test(`changing ${setting} during an effort save pauses the queued prompt`, async t => {
    const { window, state, queue, reconnect, click, requests, pending } = offlineChat(t);
    const routing = { adhocMode: "auto", projectMode: "none" };
    window.__fwPromptRouting = routing;
    state.delegation = { mode: "full", enabled: true };
    const change = {
      Backlog: changed => { window.__fwSaveBacklogOn = !changed; },
      Clarify: changed => { state.askClarifyByMode.default = changed; },
      "Ad-Hoc": changed => { routing.adhocMode = changed ? "adhoc" : "auto"; },
      project: changed => { routing.projectMode = changed ? "auto_rag" : "none"; },
      delegation: changed => { state.delegation.enabled = !changed; }
    }[setting];
    change(false);
    const item = queue("save this");
    const finishSave = startEffortSave(window);
    const sent = reconnect();
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(item.sending, true);
    assert.equal(requests.length, 0);
    change(true);
    await Promise.all([finishSave(), sent]);
    assert.deepEqual(requests, []);
    assert.equal(pending[0], item);
    assert.match(item.failed, /routing/i);
    change(false);
    await click("Retry");
    assert.equal(requests.length, 1, item.failed);
    assert.equal(!!requests[0].save_to_backlog, setting === "Backlog");
    assert.equal(requests[0].prompt_id, item.id);
    assert.equal(pending.length, 0);
  });
}

test("a completed effort save with unchanged routing sends the queued prompt once", async t => {
  const { window, queue, reconnect, requests, pending } = offlineChat(t);
  const item = queue("keep the route");
  const finishSave = startEffortSave(window);
  const sent = reconnect();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(item.sending, true);
  assert.equal(requests.length, 0);
  await Promise.all([finishSave(), sent]);
  assert.deepEqual(requests.map(r => r.prompt_id), [item.id]);
  assert.equal(pending.length, 0);
});

test("an identical confirmed prompt survives deduplication and queued text stays copyable", async t => {
  const { window, queue, reconnect, requests } = offlineChat(t);
  const copied = [];
  Object.defineProperty(window.navigator, "clipboard", {
    value: { writeText: async text => { copied.push(text); } }
  });
  window.__fwOrchAddEntry("user", "You", "same");
  const item = queue("same");
  item.entry.row.querySelector(".fw-md-copy").click();
  await reconnect();
  assert.deepEqual(copied, ["same"]);
  assert.deepEqual(requests[0].history, [{ role: "user", content: "same" }]);
  item.entry.row.querySelector(".fw-md-copy").click();
  assert.deepEqual(copied, ["same", "same"]);
});

function assertDeliveryOrder(window, requests, messages) {
  assert.deepEqual(requests.map(r => r.prompt), messages);
  const turns = [];
  for (const request of requests) {
    assert.deepEqual(request.history, turns);
    turns.push({ role: "user", content: request.prompt },
      { role: "assistant", content: "reply to " + request.prompt });
  }
  const rows = window.document.querySelectorAll("#orchStream .orch-entry");
  assert.deepEqual([...rows].map(row => ({ role: row.dataset.kind, content: row.dataset.rawMessage })), turns);
}

test("retry keeps a completed online turn ahead of both paused prompts", async t => {
  const { window, state, queue, reconnect, click, requests, pending } = offlineChat(t);
  const first = queue("A");
  queue("B");
  state.askClarifyByMode.default = true;
  await reconnect();
  assert.match(first.failed, /routing/);
  assert.equal(requests.length, 0);
  state.askClarifyByMode.default = false;
  const result = await window.__fwOrchDispatchPrompt("X");
  assert.equal(result.ok, true);
  assert.equal(pending.length, 2);
  await click("Retry");
  assert.equal(pending.length, 0);
  assertDeliveryOrder(window, requests, ["X", "A", "B"]);
});

test("three queued prompts retain conversational order in both the next request and the stream", async t => {
  const { window, queue, reconnect, requests } = offlineChat(t);
  for (const text of ["A", "B", "C"]) queue(text);
  await reconnect();
  assertDeliveryOrder(window, requests, ["A", "B", "C"]);
});

test("bundled user styles apply to pending rows and exclude them from non-user styles", t => {
  const { window, queue } = offlineChat(t);
  const { document } = window;
  const stream = document.getElementById("orchStream");
  stream.insertAdjacentHTML("beforebegin", '<div id="orchPage" class="is-docked-main">' +
    '<div id="fwChatsSidebar" class="fw-main-console"></div><div class="fw-chats-main"></div></div>');
  document.querySelector(".fw-chats-main").append(stream);
  const pending = queue("queued").entry.row;
  const user = window.__fwOrchAddEntry("user", "You", "sent").row;
  const assistant = window.__fwOrchAddEntry("assistant", "Assistant", "reply").row;
  for (const css of [bundle("dashboard.css"), readFileSync("web/assets/styles/main-console-editorial.css", "utf8")]) {
    const sheet = document.createElement("style");
    sheet.textContent = css;
    document.head.append(sheet);
  }
  assert.equal(pending.dataset.kind, "user-pending");
  assert.ok(pending.matches('[data-kind|="user"]'));
  assert.ok(!pending.matches(':not([data-kind|="user"])'));
  for (const docked of [true, false]) {
    document.getElementById("orchPage").classList.toggle("is-docked-main", docked);
    const styles = row => {
      const { alignSelf, maxWidth, padding, borderRadius } = window.getComputedStyle(row);
      return { alignSelf, maxWidth, padding, borderRadius, fontSize: window.getComputedStyle(row.querySelector(".fw-md")).fontSize };
    };
    const queuedStyle = styles(pending);
    assert.deepEqual(queuedStyle, styles(user));
    assert.equal(queuedStyle.alignSelf, "flex-end");
    assert.notEqual(styles(assistant).alignSelf, "flex-end");
  }
});
