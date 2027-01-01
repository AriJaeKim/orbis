const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const raw = require("./support/web_page.cjs").dashboardPage();
const html = raw;

function section(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return html.slice(i, j);
}
const script = id => section('<script id="' + id + '">', "</script>").replace(/^[^>]+>/, "");
const ensure = require("./chat_thread_selection.cjs")(html) + section("async function ensureConversationThread(", "window.__fwEnsureConversationThread =");
const live = section("function isAdhocRoutingActive()", "window.__fwOrchAddEntry =");
const noop = () => {};
const topic = { thread_id: "sky", title: "Ocean shaders", project_id: "SkySeas" };

function setup(storage = new Map()) {
  const calls = [], toasts = [], prompts = [];
  const select = {}, input = {}, auto = {};
  const toggle = { attrs: {}, setAttribute(k, v) { this.attrs[k] = v; }, getAttribute(k) { return this.attrs[k]; } };
  const element = () => ({ dataset: {}, addEventListener: noop, append: noop, setAttribute: noop, replaceChildren: noop,
    querySelector: () => null, remove() { this.isConnected = false; }, isConnected: true });
  const form = { querySelector: key => ({ textarea: input, input: auto })[key] || element() };
  const pane = { querySelector: key => key === "form" ? form : element() };
  const elements = { mainConsoleRoute: select, stayInConsoleToggle: toggle, sideChat: pane, sideToggle: element() };
  const window = { innerWidth: 1280, __fwActiveChatThreadId: "main-console",
    showToast: msg => toasts.push(msg),
    __fwSteerQueue: { currentKey: () => window.__fwActiveChatThreadId } };
  const ctx = vm.createContext({
    fwPanelReadsInvalidate: noop,
    window, $: noop, updateGoalClarity: noop, document: { getElementById: id => elements[id], createElement: element },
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
    submitComposer: async (_, opts) => {
      prompts.push({ active: window.__fwActiveChatThreadId, target: opts && opts.targetThreadId });
      return { ok: true, aborted: true };
    }
  });
  vm.runInContext(script("mainConsoleRouteScript") + script("sideChatScript"), ctx);
  vm.runInContext(ensure + "\nwindow.__fwEnsureConversationThread = ensureConversationThread;\n" + live, ctx);
  return { ctx, window, route: window.__fwMainConsoleRoute, calls, toasts, storage, prompts, toggle, pane };
}

// ---- Permission Mode label ----

test("composer tools show a plain Permission Mode label and keep the exact allow-list", () => {
  assert.ok(!/Claude Permission Mode/.test(html), "no provider-branded label remains");
  const menus = html.match(/<label class="mono fw-claude-perm"[\s\S]*?<\/label>/g) || [];
  assert.equal(menus.length, 2, "orch + overview composer tools menus");
  for (const menu of menus) {
    assert.match(menu, /<span class="fw-perm-label">Permission Mode<\/span>/);
    assert.match(menu, /aria-label="Permission Mode"/);
    const values = [...menu.matchAll(/<option value="([^"]*)"/g)].map(m => m[1]);
    assert.deepEqual(values, ["default", "acceptEdits", "dontAsk", "bypassPermissions"]);
  }
});

test("permission mode storage key, Claude/Auto scoping and older-daemon fallback are untouched", () => {
  assert.match(html, /const STORAGE_KEY = "fw_orch_claude_permission_mode_v1";/);
  assert.match(html, /p !== "claude" && p !== "auto"/);
  assert.match(html, /Daemon doesn't support Claude permission modes yet/);
  assert.match(html, /code !== "invalid_request"/);
  assert.match(html, /delete parsed\.permission_mode;/);
});

// ---- Stay in the console ----

test("Settings lists Stay in the console right under Main Console Send Routing", () => {
  const group = section('<div class="setting-group-label">Main Console</div>', '<div class="setting-group" id="modelCatalogPanel">');
  assert.ok(group.indexOf("mainConsoleRoute") < group.indexOf("stayInConsoleToggle"));
  assert.match(group, />Stay in the console</);
  assert.match(group, /Keep Main Console open after sending a message instead of switching into the new or routed thread\./);
  assert.match(group, /id="stayInConsoleToggle" type="button" role="switch" aria-checked="false"/);
  assert.match(group, /class="hw-toggle"/);
});

test("Stay in the console defaults off, persists as fw.stayInConsole and ignores non-boolean input", () => {
  const first = setup();
  assert.equal(first.route.stayInConsole(), false);
  assert.equal(first.toggle.attrs["aria-checked"], "false");
  assert.equal(first.route.setStayInConsole(true), true);
  assert.equal(first.storage.get("fw.stayInConsole"), "1");
  assert.equal(first.toggle.attrs["aria-checked"], "true");
  assert.equal(setup(first.storage).route.stayInConsole(), true);
  assert.equal(first.route.setStayInConsole("yes"), false);
  assert.equal(first.storage.get("fw.stayInConsole"), "0");
  first.toggle.onclick();
  assert.equal(first.route.stayInConsole(), true);
  first.toggle.onclick();
  assert.equal(first.route.stayInConsole(), false);
  assert.equal(setup(new Map([["fw.stayInConsole", "garbage"]])).route.stayInConsole(), false);
});

test("default behavior still switches into the new thread", async () => {
  const { ctx, calls, prompts, toasts } = setup();
  await ctx.dispatchLiveOrchPrompt("unrelated payroll");
  assert.deepEqual(calls, [], "the prompt creates its thread");
  const [id] = ctx.window.__fwPendingThreadCreates.keys();
  assert.equal(ctx.window.__fwActiveChatThreadId, id);
  assert.deepEqual(prompts, [{ active: id, target: id }]);
  assert.deepEqual(toasts, []);
});

test("stay on: the new thread gets the prompt while Main Console stays active", async () => {
  const { ctx, route, calls, prompts, toasts } = setup();
  route.setStayInConsole(true);
  ctx.allThreads = [];
  await ctx.dispatchLiveOrchPrompt("unrelated payroll");
  assert.deepEqual(calls, [], "the prompt creates its thread");
  const [id] = ctx.window.__fwPendingThreadCreates.keys();
  assert.equal(ctx.window.__fwActiveChatThreadId, "main-console");
  assert.equal(ctx.activeThreadId, "main-console");
  assert.deepEqual(prompts, [{ active: "main-console", target: id }]);
  assert.deepEqual(toasts, ['Sent to "unrelated payroll" \u00b7 staying in Main Console']);
  assert.ok(ctx.allThreads.some(t => (t.thread_id || t.id) === id), "new thread is listed for RUNNING NOW");
});

test("stay on + auto_thread: matched thread receives the prompt without loading it", async () => {
  const { ctx, route, calls, prompts, toasts } = setup();
  route.setStayInConsole(true);
  route.set("auto_thread");
  await ctx.dispatchLiveOrchPrompt("ocean skyseas");
  assert.deepEqual(calls, []);
  assert.equal(ctx.window.__fwActiveChatThreadId, "main-console");
  assert.deepEqual(prompts, [{ active: "main-console", target: "sky" }]);
  assert.deepEqual(toasts, ['Sent to "Ocean shaders" \u00b7 staying in Main Console']);
});

test("stay on + auto_thread without a match still creates a thread and stays", async () => {
  const { ctx, route, calls, prompts } = setup();
  route.setStayInConsole(true);
  route.set("auto_thread");
  await ctx.dispatchLiveOrchPrompt("unrelated payroll");
  assert.deepEqual(calls, [], "the prompt creates its thread");
  const [id] = ctx.window.__fwPendingThreadCreates.keys();
  assert.deepEqual(prompts, [{ active: "main-console", target: id }]);
});

test("stay on + auto_side_chat: saves a background draft note and never opens the thread", async () => {
  const key = "fw_side_chat_v1:thread:sky";
  const { ctx, route, calls, prompts, toasts, storage, pane } = setup(new Map([[key, '{"draft":"unfinished"}']]));
  route.setStayInConsole(true);
  route.set("auto_side_chat");
  const text = "Ocean shaders <b>x</b>";
  const result = await ctx.dispatchLiveOrchPrompt(text);
  assert.equal(result.routedToSideChat, true);
  assert.equal(result.stayedInConsole, true);
  assert.deepEqual(calls, []);
  assert.deepEqual(prompts, []);
  assert.equal(ctx.window.__fwActiveChatThreadId, "main-console");
  assert.notEqual(pane.hidden, false, "side chat pane is not force-opened");
  const data = JSON.parse(storage.get(key));
  assert.equal(data.draft, "unfinished");
  assert.deepEqual(data.notes.map(n => [n.text, n.state]), [[text, "Draft"]]);
  assert.deepEqual(toasts, ['Saved Side Chat draft in "Ocean shaders" \u00b7 staying in Main Console']);
});

test("stay only applies from Main Console and is threaded into the prompt body", async () => {
  const { ctx, route, calls } = setup();
  route.setStayInConsole(true);
  ctx.activeThreadId = ctx.window.__fwActiveChatThreadId = "sky";
  const result = await ctx.ensureConversationThread("anything");
  assert.deepEqual(JSON.parse(JSON.stringify(result)), { threadId: "sky", created: false });
  assert.deepEqual(calls, []);
  assert.match(html, /project\?\.mainThreadId \|\| stayTargetId \|\| window\.__fwActiveChatThreadId;/);
  assert.match(html, /targetThreadId: stayTargetId \|\| undefined/);
  assert.match(html, /String\(stayTargetId \|\| window\.__fwActiveChatThreadId \|\| ""\)/);
});

// ---- Unified design ----

const unified = require("./support/web_page.cjs").pageStylesheet("assets/bundles/unified-settings.css");

test("settings controls use shared classes instead of inline max-width hacks", () => {
  assert.ok(!/max-width:\s*52%/.test(html.replace(unified, "")), "no inline max-width:52% left outside the shared CSS");
  const tag = html.match(/<select[^>]*id="mainConsoleRoute"[^>]*>/)[0];
  assert.ok(!/style=/.test(tag));
  assert.match(tag, /class="tool-select setting-control"/);
  assert.match(html, /<div class="setting-control-stack">/);
  assert.ok(!/id="settingsDefaultModel"[^>]*style=/.test(html));
});

test("unified CSS: 36px controls, shared focus ring, responsive wrap, theme tokens only", () => {
  assert.match(unified, /--fw-set-control-h: 36px/);
  assert.match(unified, /min-height: var\(--fw-set-control-h\)/);
  assert.match(unified, /:focus-visible/);
  assert.match(unified, /@media \(max-width: 480px\)/);
  assert.match(unified, /flex-wrap: wrap/);
  assert.match(unified, /#orchToolsMenu \.tool-select/);
  assert.match(unified, /#composerToolsMenu \.tool-select/);
  for (const token of ["--bg-raised", "--ink", "--ink-2", "--line", "--accent", "--accent-soft", "--accent-line"]) {
    assert.ok(unified.includes("var(" + token + ")"), token);
  }
  assert.ok(!/#[0-9a-fA-F]{3,8}\b/.test(unified), "no hex colors");
  assert.ok(!/\b(?:rgb|rgba|hsl|hsla)\(/.test(unified), "no hardcoded rgb/hsl colors");
  assert.ok(!/data-theme/.test(unified), "no per-theme forks: Light and Dark share one rule set");
});

test("line endings are preserved in the edited sections", () => {
  assert.ok(raw.includes("\r\n"));
  assert.ok(!/[^\r]\n/.test(unified), "unified CSS block is CRLF");
  const group = section('<div class="setting-group-label">Main Console</div>', '<div class="setting-group" id="modelCatalogPanel">');
  // web/index.html is stored with LF; a CR here would mean one edit mixed line endings in.
  assert.ok(!group.includes("\r"), "Main Console settings group is LF");
});
