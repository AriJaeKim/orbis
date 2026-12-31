// A new chat is created by its first prompt: one request, no history read, "Sent" on 202.
const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("./support/web_page.cjs").dashboardPage();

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
    window, AbortController, Headers, Response, location: { origin: "http://127.0.0.1" }, setTimeout, clearTimeout, URL, state: { attachments: [] }, apiProfiles: new Map(),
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
      requests.push([url, body, init]);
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
  assert.equal(body.history, undefined);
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

const threadSaved = (body) => reply(201, { thread: { id: body.id } });
const refusal = (status, code) => reply(status, { ok: false, error: { code } });

test("a refused prompt saves its chat, and a retry continues it", async () => {
  let refused = true;
  const { ctx, window, requests } = setup((url, body) =>
    url === "/v1/threads" ? threadSaved(body) : refused ? refusal(503, "estop_active") : accept(url, body));
  const result = await ctx.dispatchLiveOrchPrompt("Plan the picnic");
  assert.deepEqual([result.ok, result.error], [false, "estop_active"]);
  const id = window.__fwActiveChatThreadId;
  assert.deepEqual(requests.map(([url]) => url), ["/v1/prompt", "/v1/threads"]);
  assert.equal(requests[1][1].id, id);
  assert.equal(requests[1][1].initial_message, "Plan the picnic");
  assert.equal(window.__fwPendingThreadCreates.size, 0);
  assert.equal(ctx.allThreads[0].persisted, true);

  refused = false;
  const { prompt_id: promptId } = requests[0][1];
  await ctx.dispatchLiveOrchPrompt("Plan the picnic", { targetThreadId: id, skipEnsureThread: true, promptId });
  const retry = requests[2][1];
  assert.deepEqual([retry.thread_id, retry.prompt_id, retry.create_thread], [id, promptId, undefined]);
});

test("a retry repeats the same thread and prompt IDs while the chat is unsaved", async () => {
  let down = true;
  const { ctx, window, events, requests } = setup((...args) => down ? refusal(503, "busy") : accept(...args));
  assert.equal((await ctx.dispatchLiveOrchPrompt("Plan the picnic")).ok, false);
  const id = window.__fwActiveChatThreadId;
  assert.equal(window.__fwPendingThreadCreates.get(id).sent, true);
  down = false;
  const prompts = () => requests.filter(([url]) => url === "/v1/prompt").map(([, body]) => body);
  const { prompt_id: promptId } = prompts()[0];
  await ctx.dispatchLiveOrchPrompt("Plan the picnic", { targetThreadId: id, skipEnsureThread: true, promptId });
  assert.deepEqual(prompts().map((body) => [body.create_thread.id, body.prompt_id]), [[id, promptId], [id, promptId]]);
  assert.ok(events.includes("history read"), "the first try may have saved a turn");
});

test("a first prompt whose response was lost marks its chat saved once recovered", async () => {
  const { ctx, window, requests } = setup(() => { throw new TypeError("Failed to fetch"); });
  const result = await ctx.dispatchLiveOrchPrompt("Plan the picnic");
  assert.equal(result.reply, "answer", JSON.stringify(result));
  assert.equal(window.__fwPendingThreadCreates.size, 0);
  assert.equal(ctx.allThreads[0].persisted, true);
  assert.equal(requests.length, 1);
});

test("a chat that an earlier send created continues without creating it again", async () => {
  const { ctx, window, requests } = setup((url, body) =>
    body.create_thread ? refusal(409, "create_thread_exists") : accept(url, body));
  assert.equal((await ctx.dispatchLiveOrchPrompt("Plan the picnic")).ok, true);
  const [first, second] = requests.map(([, body]) => body);
  assert.deepEqual([requests.length, second.thread_id, second.create_thread], [2, first.create_thread.id, undefined]);
  assert.equal(window.__fwPendingThreadCreates.size, 0);
});

test("another conflict is reported, not sent again", async () => {
  const { ctx, requests } = setup((url, body) =>
    url === "/v1/threads" ? threadSaved(body) : refusal(409, "thread_busy"));
  assert.equal((await ctx.dispatchLiveOrchPrompt("Plan the picnic")).ok, false);
  assert.deepEqual(requests.map(([url]) => url), ["/v1/prompt", "/v1/threads"]);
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

/** The page's own catalog and private bearer code, with one registered provider of each kind. */
function setupProviders(provider, bearer, respond = accept) {
  const page = setup(respond);
  page.ctx.resolveComposerSelection = () => ({ provider, model: "Auto", effort: "Auto" });
  vm.runInContext([
    section("  const BUILTIN_COMPOSER_PROVIDERS =", "  let discovered = {}") + "let discovered = {};",
    section("  function formatEffortLabel(", "  window.__fwReloadModelCatalog ="),
    section("  const harnessTargets =", "  window.sendProjectPrompt =")
  ].join("\n"), page.ctx);
  page.ctx.mergeModelCatalog(
    { providers: [{ provider: "claude", available: true, models: ["claude-opus-5-5"] }],
      catalog: [{ provider: "plugin", id: "plugin-model" }] }, {}, {},
    { providers: [
      { id: "unsloth", display_name: "Unsloth", kind: "openai_compatible", ingested_models: ["unsloth/model"] },
      { id: "my-cli", display_name: "My CLI", kind: "custom_cli", default_model: "cli-model" },
      { id: "ollama", display_name: "My Ollama", kind: "ollama", default_model: "llama" }
    ] });
  vm.runInContext("harnessTargets.set('harness:my-aider', 'Default'); harnessBearer = " + JSON.stringify(bearer), page.ctx);
  return page;
}

test("a registered custom provider or harness is sent with the private bearer", async () => {
  for (const [name, id] of [["Unsloth", "unsloth"], ["harness:my-aider", "harness:my-aider"]]) {
    const { ctx, requests } = setupProviders(name, "synthetic");
    assert.equal((await ctx.dispatchLiveOrchPrompt("Plan the picnic")).ok, true);
    assert.equal(requests.length, 1);
    const [url, body, init] = requests[0];
    assert.deepEqual([url, body.provider], ["/v1/prompt", id]);
    assert.equal(init.headers.Authorization, "Bearer synthetic", name);
    assert.equal(init.credentials, "same-origin");
    assert.equal(init.redirect, "error");
    assert.doesNotMatch(init.body, /synthetic/);
  }
});

test("the older-daemon retry for a custom provider keeps the private bearer", async () => {
  const { ctx, requests } = setupProviders("Unsloth", "synthetic", (url, body) =>
    url === "/v1/threads" ? threadSaved(body) : body.create_thread ? REJECTED : accept(url, body));
  assert.equal((await ctx.dispatchLiveOrchPrompt("Plan the picnic")).ok, true);
  const prompts = requests.filter(([url]) => url === "/v1/prompt");
  assert.deepEqual(prompts.map(([, , init]) => init.headers.Authorization), ["Bearer synthetic", "Bearer synthetic"]);
});

test("built-in, catalog-only and CLI providers never receive the private bearer", async () => {
  for (const name of ["Auto", "Claude", "plugin", "My CLI"]) {
    const { ctx, requests } = setupProviders(name, "synthetic");
    assert.equal((await ctx.dispatchLiveOrchPrompt("Plan the picnic")).ok, true, name);
    assert.equal(requests[0][2].headers.Authorization, undefined, name);
    assert.equal(requests[0][2].redirect, undefined, name);
  }
});

test("with Auto selected, a Core sends the bearer when the daemon would run its custom target", async () => {
  for (const [core, expected] of [
    [{ provider: "unsloth" }, "Bearer synthetic"],
    [{ provider: " Unsloth " }, "Bearer synthetic"],
    [{ provider: "Harness:my-aider" }, "Bearer synthetic"],
    [{ harness: "my-aider" }, "Bearer synthetic"],
    [{ provider: "claude" }, undefined],
    [{ provider: "" }, undefined],
    [{ provider: "unsloth", harness: "my-aider", profile: "local-only" }, undefined]
  ]) {
    const { ctx, requests } = setupProviders("Auto", "synthetic");
    const row = { id: "my-core", profile: "inherit", harness: "", ...core };
    vm.runInContext("(() => { const rows = [" + JSON.stringify(row) + "], current = () => 'my-core';" +
      section("  window.userCores = {", "  async function api(path") + "})()", ctx);
    assert.equal((await ctx.dispatchLiveOrchPrompt("Plan the picnic")).ok, true);
    const [, body, init] = requests[0];
    assert.deepEqual([body.provider, body.core_id], ["auto", "my-core"]);
    assert.equal(init.headers.Authorization, expected, JSON.stringify(core));
  }
});

test("a saved provider that shares a built-in ID uses the bearer only when connected", async () => {
  for (const [bearer, expected] of [["synthetic", "Bearer synthetic"], ["", undefined]]) {
    const { ctx, requests } = setupProviders("Ollama", bearer);
    assert.equal((await ctx.dispatchLiveOrchPrompt("Plan the picnic")).ok, true);
    assert.equal(requests[0][1].provider, "ollama");
    assert.equal(requests[0][2].headers.Authorization, expected);
  }
});

test("without a bearer a custom provider prompt is not sent, says how to connect, and keeps the chat", async () => {
  for (const name of ["Unsloth", "harness:my-aider"]) {
    const { ctx, window, requests } = setupProviders(name, "", (url, body) =>
      url === "/v1/threads" ? threadSaved(body) : accept(url, body));
    const result = await ctx.dispatchLiveOrchPrompt("Plan the picnic");
    assert.equal(result.ok, false);
    assert.match(result.error, /private daemon bearer.*127\.0\.0\.1.*Connect for this tab/);
    assert.deepEqual(requests.map(([url]) => url), ["/v1/threads"]);
    assert.equal(window.__fwPendingThreadCreates.size, 0);

    vm.runInContext('harnessBearer = "synthetic"', ctx);
    assert.equal((await ctx.dispatchLiveOrchPrompt("Plan the picnic")).ok, true);
    assert.equal(requests.at(-1)[2].headers.Authorization, "Bearer synthetic");
  }
});
