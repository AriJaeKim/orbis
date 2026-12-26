const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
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
    window, document, localStorage, navigator, state, stream, AbortController,
    $: id => document.getElementById(id) || document.createElement("div"),
    ORCH_PAGE: { streamLimit: 100 }, isOrchVisible: () => false, createReplyActivityDetails: noop,
    offlineStageCtl: null, mountStageInBubble: () => ({ refresh: noop, destroy: noop }),
    makeSvg: () => document.createElement("i"), PromptTraceStore: { setPendingConnection: noop },
    confirm: () => true, jumpToLatest: noop, showToast: noop, afterSendPaint: noop,
    getDelegationSummary: noop, setOrchSendRunning: noop, setStatus: noop,
    fwResolvedRouteLabel: noop, activePromptAbort: null, apiProfiles: new Map(), autoDefaults: { Auto: "Auto" },
    fetch: async (url, init) => {
      const body = JSON.parse(init.body);
      requests.push(body);
      if (body.prompt === "lost") throw Error("connection lost");
      return Response.json({ ok: true, reply: "reply to " + body.prompt });
    }
  });
  vm.runInContext(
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
