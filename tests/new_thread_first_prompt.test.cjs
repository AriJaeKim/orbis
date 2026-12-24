// A new chat is created by its first prompt: one request, no history read, "Sent" on 202.
const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");

function section(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return html.slice(i, j);
}
const noop = () => {};
const reply = (status, body) => ({
  status, ok: status >= 200 && status < 300, json: async () => body, clone() { return this; }
});
const REJECTED = reply(400, { ok: false, error: { code: "invalid_request" } });

/** `respond(url, body)` answers each request. Everything the user would notice lands in `events`. */
function setup(respond) {
  const events = [], requests = [];
  const element = () => ({ dataset: {}, classList: { add: noop, remove: noop, contains: () => false },
    addEventListener: noop, append: noop, setAttribute: noop, isConnected: true, remove: noop,
    querySelector: () => null, querySelectorAll: () => [] });
  const receipt = { ...element(), classList: { contains: (name) => name === "orch-send-state" },
    set textContent(text) { events.push("receipt " + text); } };
  const row = { ...element(), querySelector: (key) => key === ".orch-send-state" ? receipt : null };
  const window = { innerWidth: 1280, __fwActiveChatThreadId: "main-console", __fwWorkingTurns: new Map() };
  const ctx = vm.createContext({
    window, AbortController, setTimeout, clearTimeout, URL, state: { attachments: [] }, apiProfiles: new Map(),
    instanceIds: new Map(), harnessHeaders: noop,
    document: { getElementById: () => null, createElement: element, querySelectorAll: () => [],
      documentElement: { getAttribute: noop } },
    localStorage: { getItem: () => null, setItem: noop }, $: () => element(),
    MAIN_CONSOLE_ID: "main-console", activeThreadId: "main-console", allThreads: [], localThreadsCache: new Map(),
    titleEl: null, orchTitleEl: null, srcTagEl: null, isDockedOrch: false, orchStream: element(),
    withMainConsole: (rows) => rows, renderThreadList: noop, inline: {}, draft: {}, afterSendPaint: noop,
    updateGoalClarity: noop, renderAttachments: noop, fwPanelReadsInvalidate: noop, jumpToLatest: noop,
    setStatus: noop, showToast: noop, addEntry: () => ({ row }), activePromptAbort: null,
    resolveComposerSelection: () => ({ provider: "Auto", model: "Auto", effort: "Auto" }),
    getAskClarify: () => false, getDelegationSummary: noop, openPromptConsoleForSubmission: noop,
    setOrchSendRunning(running, promptId, threadId) {
      events.push(running ? "work card" : "work done");
      if (!running) return void window.__fwWorkingTurns.delete(threadId);
      window.__fwWorkingTurns.set(threadId, {
        threadId, promptId, snapshotHistory: async () => events.push("history read"),
        recoverReply: async () => ({ ok: true, reply: "answer", thread_id: threadId })
      });
    },
    fwResolvedRouteLabel: () => "", _fwTurnKey: (id) => id, _fwViewedTurnKey: () => "",
    fetch: async (url, init) => {
      const body = JSON.parse(init.body);
      events.push(init.method + " " + url);
      requests.push([url, body]);
      return respond(url, body);
    }
  });
  window.fwReplySettings = { projectFor: noop, notify: noop };
  vm.runInContext(require("./chat_thread_selection.cjs")(html) +
    section("async function ensureConversationThread(", "window.__fwEnsureConversationThread =") +
    "\nwindow.__fwEnsureConversationThread = ensureConversationThread;\n" +
    section("function selectedDestination()", "window.__fwOrchAddEntry =") +
    section("async function submitComposer(", "const onboardingDraft ="), ctx);
  return { ctx, window, events, requests };
}

const accept = (_, body) => reply(202, {
  ok: true, accepted: true, prompt_id: body.prompt_id, thread_id: body.create_thread?.id ?? body.thread_id
});

test("the first prompt creates its thread in one request and shows Sent when accepted", async () => {
  const { ctx, window, events, requests } = setup(accept);
  const result = await ctx.dispatchLiveOrchPrompt("Plan the picnic");
  assert.equal(result.reply, "answer", JSON.stringify(result));
  assert.deepEqual(events.slice(0, 4), ["receipt Working…", "work card", "POST /v1/prompt", "receipt Sent"]);
  assert.equal(requests.length, 1);
  const [[, body]] = requests;
  assert.equal(body.thread_id, undefined);
  assert.equal(body.async, true);
  assert.equal(body.log_in_thread, true);
  const { id, ...thread } = body.create_thread;
  assert.match(id, /^thr_/);
  assert.deepEqual(thread, { title: "Plan the picnic", provider: "auto", model: "auto", initial_message: "Plan the picnic" });
  assert.equal(window.__fwPendingThreadCreates.size, 0);
  assert.equal(ctx.allThreads[0].persisted, true);

  await ctx.dispatchLiveOrchPrompt("And the food");
  assert.equal(requests[1][1].thread_id, id);
  assert.equal(requests[1][1].create_thread, undefined);
  assert.ok(events.includes("history read"), "an existing thread is still read first");
});

test("a retry repeats the same thread and prompt IDs", async () => {
  let fail = true;
  const { ctx, window, events, requests } = setup((...args) => fail ? reply(503, { ok: false, error: "busy" }) : accept(...args));
  assert.equal((await ctx.dispatchLiveOrchPrompt("Plan the picnic")).ok, false);
  const id = window.__fwActiveChatThreadId;
  assert.equal(window.__fwPendingThreadCreates.get(id).sent, true);
  fail = false;
  const { prompt_id: promptId } = requests[0][1];
  await ctx.dispatchLiveOrchPrompt("Plan the picnic", { targetThreadId: id, skipEnsureThread: true, promptId });
  assert.deepEqual(requests.map(([, body]) => [body.create_thread.id, body.prompt_id]), [[id, promptId], [id, promptId]]);
  assert.ok(events.includes("history read"), "the first try may have saved a turn");
});

test("an older daemon gets the thread first, then the same prompt", async () => {
  const { ctx, requests } = setup((url, body) =>
    url === "/v1/threads" ? reply(201, { thread: { id: body.id } }) : body.create_thread ? REJECTED : accept(url, body));
  assert.equal((await ctx.dispatchLiveOrchPrompt("Plan the picnic")).ok, true);
  assert.deepEqual(requests.map(([url]) => url), ["/v1/prompt", "/v1/threads", "/v1/prompt"]);
  const [first, thread, second] = requests.map(([, body]) => body);
  assert.deepEqual(thread, first.create_thread);
  const { create_thread: create, ...rest } = first;
  assert.deepEqual(second, { ...rest, thread_id: create.id });
});

test("a refused thread reports the prompt's own error once", async () => {
  const { ctx, requests } = setup(() => REJECTED);
  const result = await ctx.dispatchLiveOrchPrompt("Plan the picnic");
  assert.deepEqual([result.ok, result.error], [false, "invalid_request"]);
  assert.deepEqual(requests.map(([url]) => url), ["/v1/prompt", "/v1/threads"]);
});

test("a prompt that runs elsewhere saves its chat first", async () => {
  const { ctx, window, requests } = setup((url, body) =>
    url === "/v1/threads" ? reply(201, { thread: { id: body.id } }) : reply(200, { ok: true, reply: "answer" }));
  window.__fwSaveBacklogOn = true;
  await ctx.dispatchLiveOrchPrompt("Plan the picnic");
  assert.deepEqual(requests.map(([url]) => url), ["/v1/threads", "/v1/prompt"]);
  const [thread, prompt] = requests.map(([, body]) => body);
  assert.equal(prompt.create_thread, undefined);
  assert.equal(prompt.thread_id, thread.id);
});
