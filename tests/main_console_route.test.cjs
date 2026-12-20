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
const script = id => section('<script id="' + id + '">', "</script>").replace(/^[^>]+>/, "");
const ensure = require("./chat_thread_selection.cjs")(html) + section("async function ensureConversationThread(", "window.__fwEnsureConversationThread =");
const live = section("function selectedDestination()", "window.__fwOrchAddEntry =");
const noop = () => {};
const topic = { thread_id: "sky", title: "Ocean shaders", project_id: "SkySeas" };

test("chat startup exits before querying a partial drawer", () => {
  const init = section("(function initFwChatsWorkspace()", "let allThreads = []") + "})();";
  for (const missing of ["fwChatsSidebar", "chatsMainConsoleBtn", "chatsThreadList", "chatsMessageStream"]) {
    const document = { getElementById: id => id === missing ? null : {} };
    assert.doesNotThrow(() => vm.runInNewContext(init, { document }), missing);
  }
});

function setup(storage = new Map(), isolated = false) {
  const calls = [], toasts = [], select = {}, input = {}, auto = {};
  const element = () => ({ dataset: {}, addEventListener: noop, append: noop, setAttribute: noop, replaceChildren: noop,
    querySelector: () => null, remove() { this.isConnected = false; }, isConnected: true });
  const form = { querySelector: key => ({ textarea: input, input: auto })[key] || element() };
  const pane = { querySelector: key => key === "form" ? form : element() };
  const elements = { mainConsoleRoute: select, sideChat: pane, sideToggle: element() };
  const window = { innerWidth: 1280, __fwActiveChatThreadId: "main-console",
    showToast: msg => toasts.push(msg),
    __fwSteerQueue: { currentKey: () => window.__fwActiveChatThreadId } };
  const ctx = vm.createContext({
    fwPanelReadsInvalidate: noop,
    window, $: noop, URL, state: { attachments: [] }, updateGoalClarity: noop, renderAttachments: noop,
    document: { getElementById: id => elements[id], createElement: element },
    localStorage: { getItem: k => storage.get(k) ?? null, setItem: (k, v) => storage.set(k, v) },
    MAIN_CONSOLE_ID: "main-console", activeThreadId: "main-console", allThreads: [topic],
    localThreadsCache: new Map(), titleEl: null, orchTitleEl: null, srcTagEl: null, isDockedOrch: false,
    orchStream: { ...element(), querySelectorAll: () => [] }, withMainConsole: rows => rows,
    renderThreadList: noop, renderSideChatsBar: noop, inline: {}, draft: {}, afterSendPaint: noop,
    addEntry: () => ({ row: element() }), jumpToLatest: noop, setOrchSendRunning: noop, setStatus: noop,
    loadThread: async id => { calls.push("load " + id); ctx.activeThreadId = window.__fwActiveChatThreadId = id; },
    fetch: async (url, init) => {
      calls.push(init.method + " " + url);
      return { ok: true, json: async () => ({ thread: { id: "fresh" } }) };
    },
    submitComposer: async () => {
      calls.push("prompt " + window.__fwActiveChatThreadId);
      return { ok: true, aborted: true };
    }
  });
  if (!isolated) vm.runInContext(script("mainConsoleRouteScript") + script("sideChatScript"), ctx);
  vm.runInContext(ensure + "\nwindow.__fwEnsureConversationThread = ensureConversationThread;\n" + live +
    section("function removeAttachments(", "function renderAttachments("), ctx);
  return { ctx, window, route: window.__fwMainConsoleRoute, calls, toasts, select, storage, pane, input, auto };
}

test("Settings defaults safely, persists each option and rejects unknown values", () => {
  const { route, select, storage } = setup();
  assert.equal(route.get(), "new_thread");
  for (const mode of ["auto_thread", "auto_side_chat", "new_thread"]) {
    select.value = mode;
    select.onchange();
    assert.equal(route.get(), mode);
    assert.equal(storage.get("fw.mainConsoleRoute"), mode);
    assert.equal(setup(storage).select.value, mode);
    assert.equal(route.set("invalid"), false);
    assert.equal(route.get(), mode);
  }
  storage.set("fw.mainConsoleRoute", "bogus");
  assert.equal(setup(storage).route.get(), "new_thread");
});

test("keyword evidence beats activity, skips consoles and archives, and respects project scope", () => {
  const { matchThread } = setup().route;
  const excluded = ["main", "main-console", "subs-console", "schedule:nightly"].map(id => ({ id, title: "Ocean SkySeas" }));
  excluded.push({ id: "old", archived: true, title: "Ocean SkySeas" });
  const other = { id: "other", title: "Ocean", status: "running", project_id: "elsewhere" };
  assert.equal(matchThread("SKYSEAS: ocean!", [...excluded, other, topic]), topic);
  assert.equal(matchThread("ocean shaders", [topic, other], { project_id: "elsewhere" }), other);
  assert.equal(matchThread("please continue", [other, { ...other, id: "two" }], { project_id: "elsewhere" }), null);
  const recent = { ...topic, updated_at: new Date().toISOString() };
  assert.equal(matchThread("continue", [recent], { project_id: "SkySeas" }), recent);
  assert.equal(matchThread("continue", [topic], { project_id: "SkySeas" }), null);
  assert.equal(matchThread("ocean shaders", [topic, recent]), recent);
  const message = { id: "msg", last_message: "café renderer" };
  assert.equal(matchThread("CAFÉ renderer", [message]), message);
  assert.equal(matchThread("ocean", [topic]), null);
});

test("default and standalone instantSend extraction create a thread even on exact match", async () => {
  for (const isolated of [true, false]) {
    const { ctx, calls } = setup(new Map(), isolated);
    const result = await ctx.ensureConversationThread("Ocean shaders", { isConnected: true });
    assert.equal(result.created, true);
    assert.deepEqual(calls, ["POST /v1/threads"]);
  }
});

test("auto_thread loads the match and submits exactly once", async () => {
  const { ctx, route, calls, toasts } = setup();
  route.set("auto_thread");
  await ctx.dispatchLiveOrchPrompt("ocean skyseas");
  assert.deepEqual(calls, ["load sky", "prompt sky"]);
  assert.deepEqual(toasts, ['Routed to "Ocean shaders"']);
});

test("Side Chat opens and saves one unsent note without overwriting the existing draft", async () => {
  const key = "fw_side_chat_v1:thread:sky";
  const { ctx, route, calls, toasts, storage, pane, input } = setup(new Map([[key, '{"draft":"unfinished"}']]));
  route.set("auto_side_chat");
  const text = "Ocean shaders <script>alert(1)</script>";
  const result = await ctx.dispatchLiveOrchPrompt(text);
  assert.equal(result.routedToSideChat, true);
  assert.deepEqual(calls, ["load sky"]);
  assert.equal(pane.hidden, false);
  assert.equal(input.value, "unfinished");
  const data = JSON.parse(storage.get(key));
  assert.equal(data.draft, "unfinished");
  assert.deepEqual(data.notes.map(n => [n.text, n.state]), [[text, "Draft"]]);
  assert.deepEqual(toasts, ['Routed to Side Chat in "Ocean shaders"']);
});

test("sends the original picture through a normal chat when the saved route accepts only text", async () => {
  const { ctx, route, calls } = setup();
  route.set("auto_side_chat");
  const photo = { name: "screen.png", upload_id: "att-screen.png" };
  ctx.state.attachments.push(photo);
  const submit = ctx.submitComposer;
  const fetch = ctx.fetch;
  let resume;
  ctx.fetch = async (...args) => {
    await new Promise(resolve => { resume = resolve; });
    return fetch(...args);
  };
  let sent;
  ctx.submitComposer = (prompt, opts) => {
    sent = opts.attachments;
    return submit(prompt, opts);
  };
  const pending = ctx.dispatchLiveOrchPrompt("Ocean shaders", { attachments: ctx.state.attachments.slice() });
  const nextPhoto = { name: "next.png", upload_id: "att-next.png" };
  ctx.state.attachments.push(nextPhoto);
  resume();
  await pending;
  assert.deepEqual(calls, ["POST /v1/threads", "prompt fresh"]);
  assert.deepEqual(sent, [photo]);
  assert.deepEqual(ctx.state.attachments, [nextPhoto]);
});

test("both automatic modes create and send on no match and leave existing threads alone", async () => {
  for (const mode of ["auto_thread", "auto_side_chat"]) {
    const { ctx, route, calls } = setup();
    route.set(mode);
    await ctx.dispatchLiveOrchPrompt("unrelated payroll");
    assert.deepEqual(calls, ["POST /v1/threads", "prompt fresh"]);
    assert.equal((await ctx.ensureConversationThread("Ocean shaders")).threadId, "fresh");
    assert.equal(calls.length, 2);
  }
});

test("navigation during Side Chat routing preserves the unsent note", async () => {
  const { ctx, route, calls } = setup();
  route.set("auto_side_chat");
  let click, restore;
  ctx.document.addEventListener = (type, handler) => { if (type === "click") click = handler; };
  ctx.addEntry = () => ({ row: { isConnected: true, remove() { this.isConnected = false; },
    querySelector: () => null, append(button) { if (button.textContent === "Restore to composer") restore = button; } } });
  ctx.document.createElement = () => ({ append: noop, addEventListener: noop,
    setAttribute(key, value) { this[key] = value; }, getAttribute(key) { return this[key]; } });
  ctx.loadThread = async () => { ctx.window.__fwActiveChatThreadId = "elsewhere"; };
  const result = await ctx.dispatchLiveOrchPrompt("ocean shaders");
  assert.equal(result.ok, false);
  assert.equal(result.error, "Thread changed while routing");
  assert.equal(ctx.draft.value, "");
  assert.equal(ctx.inline.value, "");
  const [saved] = ctx.window.__fwFailedAttachmentRecoveries.values();
  assert.equal(saved.promptText, "ocean shaders");
  const restorePrompt = () => click({ target: { closest: () => restore } });
  ctx.inline.value = "new draft";
  restorePrompt();
  assert.equal(ctx.inline.value, "new draft");
  ctx.inline.value = "";
  restorePrompt();
  assert.equal(ctx.draft.value, "ocean shaders");
  assert.equal(ctx.inline.value, "ocean shaders");
  assert.equal(ctx.window.__fwFailedAttachmentRecoveries.size, 0);
  assert.deepEqual(calls, []);
});

test("a failed load restores the prompt in the original empty composer", async () => {
  const { ctx, route, calls } = setup();
  route.set("auto_thread");
  ctx.loadThread = async () => { throw Error("Load failed"); };
  const result = await ctx.dispatchLiveOrchPrompt("ocean shaders");
  assert.equal(result.ok, false);
  assert.equal(ctx.draft.value, "ocean shaders");
  assert.equal(ctx.inline.value, "ocean shaders");
  assert.deepEqual(calls, []);
});

test("direct composer returns before the prompt API on a Side Chat match", async () => {
  const { ctx, route, calls } = setup();
  route.set("auto_side_chat");
  const input = { value: "Ocean shaders" };
  ctx.$ = () => input;
  vm.runInContext(section("async function submitComposer(", "const onboardingDraft ="), ctx);
  const result = await ctx.submitComposer();
  assert.equal(result.routedToSideChat, true);
  assert.equal(input.value, "");
  assert.deepEqual(calls, ["load sky"]);
});

function mountProjectPicker(ctx, selectExisting = true) {
  ctx.window.FW_PROJECT_CREATE = {};
  const src = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/assets/project_create.js"), "utf8");
  const listeners = {};
  let projects = [{ id: "SkySeas", name: "Sky Seas" }];
  ctx.window.FW_PROJECTS_API = { list: () => projects };
  ctx.window.addEventListener = (name, fn) => { listeners[name] = fn; };
  ctx.quickBar = { appendChild: noop };
  ctx.pcListeners = [];
  ctx.setProjectCreate = noop;
  ctx.document.querySelector = noop;
  ctx.document.createElement = () => ({
    children: [], dataset: {}, style: {}, classList: { toggle: noop }, setAttribute: noop,
    append(...nodes) { nodes.forEach(n => this.appendChild(n)); },
    appendChild(n) {
      this.children.push(n);
      n.remove = () => { this.children = this.children.filter(c => c !== n); };
    },
    get options() { return this.children; },
    set value(v) { this.raw = v; },
    get value() { return this.id === "orchExistingProjectSel" && !this.options.some(o => o.value === this.raw) ? "" : this.raw; },
    querySelectorAll() { return this.children.filter(c => "userProject" in c.dataset); },
    addEventListener(name, fn) { this[name] = fn; }
  });
  vm.runInContext(src.slice(src.indexOf("const pmKey ="), src.indexOf("pmWrap.append(")) +
    (selectExisting ? "syncAll(); projGroup.children[1].children[1].click({stopPropagation(){}}); existingSel.value = 'SkySeas'; existingSel.change();" : "syncAll();"), ctx);
  return next => { if (next) projects = next; listeners["fw:projects-updated"](); };
}

for (const origin of ["sky", "main-console"]) {
  test("explicit Existing selection routes to the appointed orchestrator from " + origin, async () => {
    const { ctx, route, calls, window } = setup();
    ctx.activeThreadId = window.__fwActiveChatThreadId = origin;
    route.set("auto_thread");
    mountProjectPicker(ctx)([{ id: "SkySeas", name: "Sky Seas", orchestrator_thread_id: "lead", mainThreadId: "old" }]);
    window.__fwPromptRouting.adhocMode = "adhoc";
    window.__fwShowDestination = id => calls.push("link " + id);
    ctx.submitComposer = async (_, opts) => {
      calls.push("prompt " + opts.project.mainThreadId);
      assert.equal(opts.targetThreadId, "lead");
      return { ok: true, aborted: true };
    };
    await ctx.dispatchLiveOrchPrompt("Ocean shaders");
    assert.deepEqual(calls, ["link lead", "prompt lead"]);
  });
}

function mountNativeSubmit(ctx) {
  const output = { textContent: "B draft", classList: { add: noop, remove: noop }, setAttribute: noop };
  Object.assign(ctx, {
    AbortController, activePromptAbort: null, apiProfiles: new Map(), $: () => output,
    resolveComposerSelection: () => ({ provider: "Auto", model: "Auto" }),
    getAskClarify: noop, getDelegationSummary: noop,
  });
  ctx.document.documentElement = { getAttribute: noop };
  ctx.window.fwReplySettings = { projectFor: noop, notify: noop };
  vm.runInContext(section("async function submitComposer(", "const onboardingDraft ="), ctx);
  return output;
}

function runningComposer(origin, target) {
  const { ctx, window, calls } = setup();
  ctx.activeThreadId = window.__fwActiveChatThreadId = origin;
  mountProjectPicker(ctx)([{ id: "SkySeas", name: "Sky Seas", orchestrator_thread_id: target, mainThreadId: "old" }]);
  window.__fwWorkingTurns = new Map([[origin, { threadId: origin, promptId: "running-" + origin }]]);
  window.__fwShowDestination = noop;
  window.__fwSteerQueue.trackSteer = noop;
  window.__fwSteerQueue.matchesReceipt = vm.runInContext(
    section("function matchesReceipt(data,", "function rememberSteer(") + "matchesReceipt", ctx);
  mountNativeSubmit(ctx);
  const saved = [];
  window.__fwRecordLocalThreadMessage = (id, role, text) => saved.push([id, role, text]);
  let submit, capture;
  Object.assign(ctx, {
    demo: false, demoRunning: false, liveRunning: () => true, syncRunningComposerButtons: noop,
    form: { addEventListener(_, fn, early) { if (early) capture = fn; else submit = fn; } },
    isRunActive: () => true, isRunHere: () => true, hasAttachmentsNow: () => false,
    effectiveMode: () => "steer",
    fetch: async (url, init) => {
      const body = JSON.parse(init.body);
      if (url === "/v1/prompt") {
        calls.push([url, body.thread_id, body.project, body.prompt]);
        return { ok: true, json: async () => ({ ok: true, reply: "answer" }) };
      }
      calls.push([url, body.prompt_id, body.message]);
      return { ok: true, json: async () => ({
        ok: true, delivery: "active_turn", steer: { id: "s", target_id: body.prompt_id, requestId: body.requestId }
      }) };
    }
  });
  ctx.inline.value = ctx.draft.value = "first";
  vm.runInContext(section("const STEER_STATE_WAITING =", 'clarify.addEventListener("click"') +
    section('form.addEventListener("submit", (ev) => {', 'draft.addEventListener("input", render);'), ctx);
  const send = () => {
    const event = { preventDefault: noop, stopImmediatePropagation: () => assert.fail("queued on " + origin) };
    capture(event);
    return submit(event);
  };
  return { ctx, window, calls, saved, send };
}

for (const [origin, target] of [["a", "b"], ["b", "a"], ["a", "a"]]) {
  test("running native " + origin + " sends once to selected " + target, async () => {
    const { ctx, window, calls, saved, send } = runningComposer(origin, target);
    const pending = send();
    ctx.inline.value = ctx.draft.value = "next";
    await pending;
    await new Promise(setImmediate);
    assert.deepEqual(calls, origin === target
      ? [["/v1/prompt/steer", "running-" + target, "first"]]
      : [["/v1/prompt", target, "SkySeas", "first"]]);
    assert.deepEqual(saved, origin === target ? [] : [[target, "user", "first"], [target, "assistant", "answer"]]);
    assert.equal(window.FW_PROJECT_CREATE.pendingChoice(), null);
    assert.equal(ctx.draft.value, "next");
    assert.equal(ctx.inline.value, "next");
  });
}

test("a different project bypasses the running thread's queue capture", async () => {
  const { ctx, calls, send } = runningComposer("a", "b");
  ctx.effectiveMode = () => "queue";
  await send();
  assert.deepEqual(calls, [["/v1/prompt", "b", "SkySeas", "first"]]);
});

test("a later project choice keeps its identical draft while a matching steer finishes", async () => {
  const { ctx, window, send } = runningComposer("a", "a");
  const pending = send();
  vm.runInContext("existingSel.value = 'api-service'; existingSel.change();", ctx);
  const next = window.FW_PROJECT_CREATE.pendingChoice();
  assert.ok(next);
  await pending;
  assert.equal(window.FW_PROJECT_CREATE.pendingChoice(), next);
  assert.equal(ctx.draft.value, "first");
  assert.equal(ctx.inline.value, "first");
});

test("a rejected matching steer keeps the project choice and draft", async () => {
  const { ctx, window, send } = runningComposer("a", "a");
  const choice = window.FW_PROJECT_CREATE.pendingChoice();
  ctx.fetch = async () => ({ ok: false, status: 409 });
  await send();
  assert.equal(window.FW_PROJECT_CREATE.pendingChoice(), choice);
  assert.equal(ctx.draft.value, "first");
  assert.equal(ctx.inline.value, "first");
});

function mountT3Picker(ctx, calls) {
  const { window } = ctx;
  mountProjectPicker(ctx)([{ id: "SkySeas", name: "Sky Seas", orchestrator_thread_id: "t3:mcp:1", mainThreadId: "old" }]);
  window.V1_ROUTES = { getIntegrationsT3: "/v1/integrations/t3" };
  window.__fwShowDestination = id => calls.push("link " + id);
  vm.runInContext(require("node:fs").readFileSync(require.resolve("../web/assets/project_orchestrator.js"), "utf8") +
    section("window.fwSubmitProjectPrompt =", "async function submitComposer("), ctx);
}

for (const origin of ["main-console", "sky", "t3:other"]) {
  test("Existing T3 project sends once from " + origin + " and preserves edits during acceptance", async () => {
    const { ctx, window, calls } = setup();
    window.__fwActiveChatThreadId = origin;
    mountT3Picker(ctx, calls);
    const picture = { upload_id: "att-a" };
    ctx.state.attachments = [picture];
    ctx.inline.value = ctx.draft.value = "first";
    let accept;
    ctx.fetch = async (url, init) => {
      calls.push([init.method, url, JSON.parse(init.body)]);
      await new Promise(resolve => { accept = resolve; });
      return { ok: true, json: async () => ({ accepted: true }) };
    };
    if (origin === "t3:other") {
      window.__fwCurrentT3 = () => ({ id: "other" });
      ctx.$ = () => ctx.inline;
      vm.runInContext(section("async function submitComposer(", "const onboardingDraft ="), ctx);
      window.__fwOrchDispatchPrompt = ctx.dispatchLiveOrchPrompt;
    }
    const send = () => origin === "t3:other" ? ctx.submitComposer()
      : ctx.dispatchLiveOrchPrompt("first", { attachments: [picture] });
    const pending = send();
    await new Promise(setImmediate);
    assert.deepEqual(calls, [["POST", "/v1/integrations/t3/threads/mcp%3A1/send", { message: "first", upload_ids: ["att-a"] }]]);
    assert.equal((await send()).duplicate, true);
    ctx.state.attachments.push({ upload_id: "next" });
    if (origin !== "main-console") ctx.inline.value = ctx.draft.value = "next";
    accept();
    assert.equal((await pending).accepted, true);
    assert.equal(calls.length, 2);
    assert.equal(calls[1], "link t3:mcp:1");
    assert.equal(window.__fwPromptRouting.existingProject, "SkySeas");
    assert.equal(window.FW_PROJECT_CREATE.pendingChoice(), null);
    assert.equal(ctx.draft.value, origin === "main-console" ? "" : "next");
    assert.equal(ctx.inline.value, ctx.draft.value);
    assert.deepEqual(ctx.state.attachments, [{ upload_id: "next" }]);
  });
}

test("T3 acceptance leaves a later picker choice and its draft intact", async () => {
  const { ctx, window, calls } = setup();
  mountT3Picker(ctx, calls);
  ctx.inline.value = ctx.draft.value = "same text";
  ctx.fetch = async () => ({ ok: true, json: async () => ({ accepted: true }) });
  const pending = ctx.dispatchLiveOrchPrompt("same text");
  vm.runInContext("existingSel.value = 'api-service'; existingSel.change();", ctx);
  const next = window.FW_PROJECT_CREATE.pendingChoice();
  assert.ok(next);
  assert.equal((await pending).accepted, true);
  assert.equal(window.FW_PROJECT_CREATE.pendingChoice(), next);
  assert.equal(window.__fwPromptRouting.existingProject, "api-service");
  assert.equal(ctx.inline.value, "same text");
});

test("unconfirmed T3 project keeps the choice and draft without native fallback", async () => {
  const { ctx, window, calls } = setup();
  window.__fwActiveChatThreadId = "sky";
  mountT3Picker(ctx, calls);
  const choice = window.FW_PROJECT_CREATE.pendingChoice();
  ctx.inline.value = ctx.draft.value = "retry";
  const result = await ctx.dispatchLiveOrchPrompt("retry");
  assert.equal(result.ok, false);
  assert.deepEqual(calls, ["POST /v1/integrations/t3/threads/mcp%3A1/send"]);
  assert.equal(window.FW_PROJECT_CREATE.pendingChoice(), choice);
  assert.equal(ctx.draft.value, "retry");
});

test("unappointed project immediately links its new ad-hoc thread on acceptance", async () => {
  const { ctx, calls, window } = setup();
  mountProjectPicker(ctx);
  let link;
  ctx.document.createElement = () => ({ addEventListener: (_, fn) => { link = fn; } });
  window.__fwLoadChatThread = ctx.loadThread;
  window.__fwRegisterAdhocThread = t => calls.push("register " + t.id);
  ctx.liveRunning = () => false;
  ctx.submitComposer = async (_, opts) => {
    assert.equal(opts.adhoc, true);
    return { ok: true, ad_hoc: true, thread: { id: "worker", status: "running" } };
  };
  await ctx.dispatchLiveOrchPrompt("Ocean shaders");
  assert.deepEqual(calls, ["register worker"]);
  link();
  assert.deepEqual(calls, ["register worker", "load worker"]);
});

test("failed send leaves a saved idle thread and clears the live turn", async () => {
  const { ctx, calls } = setup();
  ctx.setOrchSendRunning = (active, _, id) => calls.push([active, id]);
  ctx.submitComposer = async () => ({ ok: false, error: "rejected" });
  assert.equal((await ctx.dispatchLiveOrchPrompt("New task")).ok, false);
  assert.deepEqual(calls, ["POST /v1/threads", [true, "fresh"], [false, "fresh"]]);
  assert.equal(ctx.allThreads[0].status, "idle");
  assert.equal(ctx.allThreads[0].persisted, true);
});

test("Clarify persists and selects the conversation despite Stay and side-chat routing", async () => {
  const { ctx, calls, window, route } = setup();
  route.set("auto_side_chat");
  route.setStayInConsole(true);
  window.__fwIsSlowConnection = () => true;
  ctx.document.getElementById = id => id === "orchClarify" ? { getAttribute: () => "true" } : null;
  await ctx.dispatchLiveOrchPrompt("Ocean shaders");
  assert.deepEqual(calls, ["POST /v1/threads", "prompt fresh"]);
  assert.equal(window.__fwActiveChatThreadId, "fresh");
  assert.equal(ctx.allThreads[0].persisted, true);
});

test("an archived selection cannot silently route a prompt", async () => {
  const { ctx, calls } = setup();
  mountProjectPicker(ctx)([]);
  await assert.rejects(ctx.ensureConversationThread("hello"), /choose an existing project/i);
  assert.deepEqual(calls, []);
});

test("a rejected project create preserves the choice for retry even on a slow link", async () => {
  const { ctx, window, calls } = setup();
  ctx.activeThreadId = window.__fwActiveChatThreadId = "sky";
  mountProjectPicker(ctx);
  window.__fwIsSlowConnection = () => true;
  const create = ctx.fetch;
  ctx.fetch = async (_, init) => {
    assert.equal(JSON.parse(init.body).project_id, "SkySeas");
    return { ok: false, status: 400, json: async () => ({ error: "Could not create" }) };
  };
  await assert.rejects(ctx.ensureConversationThread("retry", { isConnected: true }), /Could not create/);
  assert.equal(window.__fwActiveChatThreadId, "sky");
  ctx.fetch = create;
  await ctx.ensureConversationThread("retry");
  assert.deepEqual(calls, ["POST /v1/threads"]);
});

test("a project change during creation stops dispatch and preserves the new choice", async () => {
  const { ctx, calls } = setup();
  mountProjectPicker(ctx);
  const send = ctx.ensureConversationThread("Ocean shaders");
  vm.runInContext("existingSel.value = 'api-service'; existingSel.change();", ctx);
  await assert.rejects(send, /Project changed/);
  assert.deepEqual(calls, ["POST /v1/threads"]);
  await ctx.ensureConversationThread("try again");
  assert.equal(ctx.allThreads[0].project_id, "api-service");
});

test("a saved Create mode cannot arm the next chat after reload", () => {
  const { ctx, storage, window } = setup();
  storage.set("fw_orch_project_mode_v1", "create");
  storage.set("fw_project_create_v1", "1");
  mountProjectPicker(ctx, false);
  assert.equal(window.__fwPromptRouting.projectMode, "none");
  vm.runInContext("projGroup.children[1].children[0].click({stopPropagation(){}})", ctx);
  assert.equal(window.__fwPromptRouting.projectMode, "create");
  assert.equal(storage.get("fw_orch_project_mode_v1"), "none");
});

for (const file of [false, true]) {
  test("switching threads preserves " + (file ? "upload and attachment send" : "message send"), async () => {
    const { V1_ROUTES } = await import("../web/assets/generated/v1-routes.js");
    const { ctx, window } = setup();
    window.V1_ROUTES = V1_ROUTES;
    let change, finishUpload, finishReply, request;
    const saved = [], visible = [];
    window.addEventListener = (name, fn) => { if (name === "fw:active-thread-changed") change = fn; };
    ctx.state.attachmentUploads = 0;
    ctx.isTextLikeFile = () => false;
    ctx.showToast = noop;
    ctx.FileReader = class { readAsDataURL() { this.result = "data:application/pdf;base64,QQ=="; this.onload(); } };
    vm.runInContext(section("const attachmentDrafts =", "window.__fwComposerSnapshot =") +
      section("async function ingestAttachedFiles(", "// Composer Ask Clarifying Questions"), ctx);
    const select = id => { ctx.setActiveChatThread(id); change(); };
    select("A");
    if (file) {
      ctx.fetch = async url => {
        assert.equal(url, "/v1/attachments");
        await new Promise(resolve => { finishUpload = resolve; });
        return { ok: true, json: async () => ({ upload_id: "upload-A" }) };
      };
      const upload = window.fwAttachFiles([{ name: "a.pdf", type: "application/pdf", size: 1 }]);
      await new Promise(setImmediate);
      select("B");
      assert.equal(ctx.state.attachmentUploads, 0);
      ctx.state.attachments.push({ name: "b.pdf" });
      finishUpload();
      assert.equal(await upload, 1);
      assert.deepEqual(Array.from(ctx.state.attachments, f => f.name), ["b.pdf"]);
      select("A");
      assert.equal(ctx.state.attachments[0].upload_id, "upload-A");
    }
    const savedMeta = [];
    window.__fwRecordLocalThreadMessage = (id, role, text, _label, _rag, meta) => {
      saved.push([id, role, text]);
      savedMeta.push(meta);
    };
    const output = mountNativeSubmit(ctx);
    ctx.fetch = async (url, init) => {
      assert.equal(url, "/v1/prompt");
      request = JSON.parse(init.body);
      await new Promise(resolve => { finishReply = resolve; });
      assert.equal(init.signal.aborted, false);
      return { ok: true, json: async () => ({ ok: true, reply: "reply A" }) };
    };
    const pending = ctx.dispatchLiveOrchPrompt("hello", { attachments: ctx.state.attachments.slice() });
    select("B");
    ctx.addEntry = (...args) => visible.push(args);
    await new Promise(setImmediate);
    if (!request) assert.fail(JSON.stringify(await pending));
    assert.equal(request.thread_id, "A");
    assert.equal(request.log_in_thread, true);
    if (file) assert.equal(request.attachments[0].upload_id, "upload-A");
    finishReply();
    assert.equal((await pending).ok, true);
    assert.deepEqual(saved.at(-1), ["A", "assistant", "reply A"]);
    assert.deepEqual(visible, []);
    assert.equal(output.textContent, "B draft");
    assert.equal(window.__fwActiveChatThreadId, "B");
    if (file) {
      assert.deepEqual([...savedMeta[0].upload_ids], ["upload-A"]);
      assert.deepEqual(Array.from(ctx.state.attachments, f => f.name), ["b.pdf"]);
    }
  });
}

test("a new thread finishes creation in the background without selecting it", async () => {
  const { ctx, window } = setup();
  const row = { isConnected: true };
  const pending = ctx.ensureConversationThread("hello", row);
  row.isConnected = false;
  ctx.setActiveChatThread("B");
  assert.equal((await pending).threadId, "fresh");
  assert.equal(window.__fwActiveChatThreadId, "B");
});

test("draft tooltip clears the pipeline pill and ordinary controls keep their offset", () => {
  const show = section("function show(e, immediate) {", 'document.addEventListener("pointerover"');
  const tip = { style: {}, showPopover: noop, getBoundingClientRect: () => ({ width: 60, height: 24 }) };
  const ctx = { tip, hide: noop, describe: () => "Prompt", innerHeight: 600, innerWidth: 800,
    document: { getElementById: () => ({ getBoundingClientRect: () => ({ top: 460, height: 32 }) }) } };
  vm.runInNewContext("let active;" + show, ctx);
  const rect = () => ({ top: 500, bottom: 540, left: 300, width: 200 });
  ctx.show({ id: "orchDraft", isConnected: true, getBoundingClientRect: rect }, true);
  assert.equal(tip.style.top, "430px");
  ctx.show({ id: "other", isConnected: true, getBoundingClientRect: rect }, true);
  assert.equal(tip.style.top, "470px");
});

test("a failed foreground turn cannot manufacture a running Main Console row", () => {
  const turns = new Map([["other", { threadId: "other" }], ["failed", { threadId: "failed" }]]);
  const ctx = { window: { __fwWorkingTurns: turns, __fwOrchPromptActive: true },
    MAIN_CONSOLE_ID: "main-console", allThreads: [], bareSubagentId: id => id };
  const source = section("function collectRunningItems()", "for (const d of collectSubagentEntries())");
  vm.runInNewContext(source + "return out; }", ctx);
  assert.equal(ctx.collectRunningItems().length, 2);
  turns.delete("failed");
  assert.deepEqual(Array.from(ctx.collectRunningItems(), t => t.thread_id), ["other"]);
});
