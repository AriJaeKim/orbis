const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { JSDOM, VirtualConsole } = require("node:module").createRequire(path.resolve(__dirname, "../desktop/package.json"))("jsdom");

const read = file => fs.readFileSync(path.resolve(__dirname, "../web", file), "utf8");
const html = require("./support/web_page.cjs").dashboardPage().replaceAll("\r\n", "\n");
const { window } = new JSDOM(html, { virtualConsole: new VirtualConsole() });
const { document } = window;
const $ = id => document.getElementById(id);
function part(start, end) {
  const i = html.indexOf(start), j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return html.slice(i, j);
}

test("custom workstreams round-trip through auto_delegation and update all three pickers", async () => {
  const patches = [];
  const saved = { enabled: true, mode: "smart", agent_count: "7", max_streams: "23" };
  const context = vm.createContext({
    document, $, window, state: { delegation: {} }, DELEGATION_MODES: { smart: { label: "Smart", short: "Smart" } },
    savePass3State() {}, renderOverviewStatus() {}, renderUnderTheHoodCard() {}, showToast() {},
    async fetch(url, init) {
      assert.equal(url, "/v1/toggles");
      if (init.method) {
        assert.equal(init.method, "PATCH");
        const patch = JSON.parse(init.body);
        patches.push(patch);
        Object.assign(saved, patch.auto_delegation);
      }
      return Response.json({ ok: true, toggles: { auto_delegation: saved } });
    }
  });
  vm.runInContext([
    part("function normalizeAgentCount(", "const ENCRYPTION_META"),
    part("function normalizeStreams(", "function savePass3State("),
    part("let _delSyncQueue =", "function setDelegationMode("),
    part("function setDelegationStreams(", "function setDelegationAgentCount("),
    part("function getDelegationSummary(", "const MAX_USAGE_STORAGE_KEY"),
    part('document.querySelectorAll("[data-del-streams]").forEach((btn) => {\n      btn.addEventListener',
      'document.querySelectorAll("[data-del-agents]")')
  ].join("\n"), context);
  await context.hydrateDelegationFromDaemon();
  const inputs = ["settingsStreamsInput", "composerStreamsInput", "orchDelegateStreams"].map($);
  assert.ok($("settingsDelegationGroup").contains(inputs[0]));
  for (const input of inputs) {
    assert.deepEqual([input.type, input.min, input.max, input.step, input.value], ["number", "1", "64", "1", "23"]);
  }
  function change(input, value) {
    input.value = value;
    input.dispatchEvent(new window.Event("change"));
  }
  for (const bad of ["0", "65", "1.5"]) change(inputs[0], bad);
  for (const [i, n] of ["37", "64", "1"].entries()) {
    change(inputs[i], n);
    assert.ok(inputs.every(input => input.value === n));
    const label = n + (n === "1" ? " stream" : " streams");
    assert.equal($("settingsStreamsTag").textContent, label);
    assert.ok($("settingsDelegateDesc").textContent.includes(label));
    assert.ok($("orchDelegate").textContent.includes(n + "x"));
  }
  for (const preset of ["auto", "unlimited"]) {
    const button = $("settingsStreamsGrid").querySelector('[data-del-streams="' + preset + '"]');
    button.click();
    assert.equal(button.getAttribute("aria-pressed"), "true");
    assert.ok(inputs.every(input => !input.value && input.placeholder === (preset === "auto" ? "Auto" : "∞")));
  }
  change(inputs[0], "17");
  change(inputs[0], "");
  await vm.runInContext("_delSyncQueue", context);
  assert.deepEqual(patches, ["37", "64", "1", "auto", "unlimited", "17", "unlimited"].map(max_streams =>
    ({ auto_delegation: { max_streams } })));
  inputs[0].focus();
  inputs[0].placeholder = "Auto";
  change(inputs[0], "");
  assert.equal(inputs[0].placeholder, "∞");
  inputs[0].blur();
  await vm.runInContext("_delSyncQueue", context);
});

test("a stream edit preserves another client's newer Off mode and agent count", async () => {
  const saved = { enabled: true, mode: "smart", agent_count: "7", max_streams: "4" };
  const state = { delegation: {} };
  const ctx = vm.createContext({
    $, window, state, DELEGATION_MODES: { smart: {}, off: {} },
    renderDelegation() {}, renderOverviewStatus() {}, savePass3State() {}, renderUnderTheHoodCard() {},
    async fetch(url, init) {
      if (init.method === "PATCH") Object.assign(saved, JSON.parse(init.body).auto_delegation);
      return Response.json({ ok: true, toggles: { auto_delegation: saved } });
    }
  });
  vm.runInContext([
    part("function normalizeAgentCount(", "const ENCRYPTION_META"),
    part("function normalizeStreams(", "function savePass3State("),
    part("let _delSyncQueue =", "function setDelegationMode("),
    part("function setDelegationStreams(", "function setDelegationAgentCount("),
  ].join("\n"), ctx);
  await ctx.hydrateDelegationFromDaemon();
  assert.equal(state.delegation.agentCount, 7);
  Object.assign(saved, { enabled: false, mode: "off", agent_count: "9" });
  ctx.setDelegationStreams("15", true);
  await vm.runInContext("_delSyncQueue", ctx);
  assert.deepEqual(saved, { enabled: false, mode: "off", agent_count: "9", max_streams: "15" });
  assert.equal(state.delegation.mode, "off");
  assert.equal(state.delegation.agentCount, 9);
});

test("Settings owns the single Auto decision control and retains direct-provider selection on refresh", () => {
  const decision = $("orchDecision"), group = $("mainConsoleRoute").closest(".setting-group");
  for (const id of ["orchDecision", "orchDecisionResult"]) {
    assert.equal(document.querySelectorAll("#" + id).length, 1);
    assert.ok(group.contains($(id)) && !$("orchCompose").contains($(id)));
  }
  assert.equal(decision.labels[0].textContent, "Decision engine for Auto");
  assert.equal($("orchDecisionResult").getAttribute("aria-live"), "polite");
  const live = $("orchDecisionAnnouncement");
  assert.ok($("orchPage").contains(live) && !group.contains(live));
  assert.equal(live.getAttribute("aria-live"), "polite");
  const announce = vm.runInNewContext(part("function showRouteDecision(", "function syncRunningComposerButtons(")
    + ";showRouteDecision", { $ });
  for (const text of ["Automatic selection", "", "Direct provider"]) {
    announce(text);
    assert.equal(live.textContent, text);
    assert.equal($("orchDecisionResult").textContent, text);
  }
  const ctx = vm.createContext({ $, Option: window.Option, targetFamily: { options: [
    { value: "auto" }, { value: "codex", textContent: "Codex" }, { value: "offline", disabled: true }
  ] } });
  const sync = new vm.Script("(() => {" + part('const decision = $("orchDecision");', 'copySelectOptions($("composerModel")') + "})()");
  sync.runInContext(ctx);
  assert.deepEqual(Array.from(decision.options, o => o.value), ["", "codex"]);
  decision.value = "codex";
  sync.runInContext(ctx);
  assert.equal(decision.value, "codex");
});

test("Main Console is pinned after filters and only its active transcript receives the reading styles", () => {
  const button = $("chatsMainConsoleBtn"), sidebar = $("fwChatsSidebar");
  const pin = button.closest(".fw-chats-main-console");
  assert.equal(pin.parentNode, sidebar);
  assert.equal(pin.previousElementSibling, $("chatsFilterChips"));
  for (const id of ["fwSidebarMainTabs", "fwChatsSearchWrap", "chatsFilterChips"]) {
    assert.ok($(id).compareDocumentPosition(pin) & window.Node.DOCUMENT_POSITION_FOLLOWING);
  }
  assert.ok(pin.compareDocumentPosition($("chatsThreadList")) & window.Node.DOCUMENT_POSITION_FOLLOWING);
  const ctx = vm.createContext({ document, window, mainConsoleBtn: button, MAIN_CONSOLE_ID: "main-console" });
  vm.runInContext(part("function setActiveChatThread(", 'mainConsoleBtn.addEventListener("click"'), ctx);
  const css = document.createElement("style");
  css.textContent = read("assets/styles/main-console-editorial.css");
  document.head.append(css);
  sidebar.nextElementSibling.append($("orchPage"));
  $("orchPage").classList.add("is-docked-main");
  $("orchStream").innerHTML = '<article class="orch-entry" data-kind="assistant"><div class="fw-md"><p>Text</p><pre><code>code</code></pre></div></article>';
  ctx.setActiveChatThread("main-console");
  assert.equal(button.getAttribute("aria-current"), "page");
  const style = sel => window.getComputedStyle(document.querySelector("#orchStream " + sel));
  assert.equal(style("p").lineHeight, "1.6");
  assert.match(style("pre").fontFamily, /--font-mono/);
  const entry = $("orchStream").firstElementChild;
  for (const kind of ["system", "delegate", "user", "assistant"]) {
    entry.dataset.kind = kind;
    const editorial = ["user", "assistant"].includes(kind);
    assert.equal(style("p").lineHeight === "1.6", editorial, kind);
    assert.equal(style("pre").lineHeight === "1.5", editorial, kind + " pre");
    for (const tag of ["pre", "code"]) {
      assert.equal(style(tag).fontVariantNumeric === "tabular-nums", editorial, kind + " " + tag);
    }
  }
  ctx.setActiveChatThread("other");
  assert.equal(button.hasAttribute("aria-current"), false);
  assert.notEqual(style("p").lineHeight, "1.6");
});

test("provider stream edits use sparse daemon fields and preserve explicit Unlimited", async () => {
  const input = document.createElement("input"), writes = [], adv = {};
  const ctx = vm.createContext({
    window: { fwUxW2: { serverToggles: async () => ({ provider_granularity: { codex: { stream_limit: 43 } } }) } },
    document, adv, FWX_DEMO: false, PROVIDERS: [{ id: "codex" }], provAdv: id => adv[id] ?? {},
    $: () => ({ querySelector: () => input }), KEYS: {}, store: { set: () => true }, clock: () => "",
    async fetch(url, init) {
      assert.equal(url, "/v1/toggles");
      if (init.method === "PATCH") writes.push(JSON.parse(init.body));
      return Response.json({ ok: true, toggles: JSON.parse(init.body) });
    }
  });
  vm.runInContext(part("async function hydrateProviderStreams()", "function initProviders()"), ctx);
  await ctx.hydrateProviderStreams();
  assert.equal(input.value, "43");
  for (const streams of [64, "unlimited"]) await ctx.saveAdv("codex", { streams });
  assert.deepEqual(writes, [64, null].map(stream_limit => ({ provider_granularity: { codex: { stream_limit } } })));
});

test("always delegation saves both transitions and a registered worker receives a read-only packet", async () => {
  const calls = [];
  const state = { delegation: { always: false } };
  const context = vm.createContext({
    document, $, window, state, DELEGATION_MODES: { smart: {} },
    normalizeStreams: v => v, savePass3State() {}, renderDelegation() {}, renderOverviewStatus() {}, renderUnderTheHoodCard() {},
    async fetch(url, init) {
      if (url === "/v1/providers/custom") return Response.json({ providers: [
        { id: "studio", base_url: "http://127.0.0.1:7777", default_model: "tiny" },
        { id: "raw_cli", base_url: "" },
        { id: "gemini", base_url: "http://127.0.0.1:7777" },
        { id: "antigravity", base_url: "http://127.0.0.1:7777" },
      ] });
      const payload = JSON.parse(init.body);
      calls.push([url, payload]);
      if (url === "/v1/delegates") return Response.json({ delegate: { id: "job" } });
      return Response.json({ toggles: { auto_delegation: { enabled: true, mode: "smart", ...payload.auto_delegation } } });
    },
  });
  vm.runInContext(part("window.fwCustomProvidersPath =", "function fwDemoActive()") +
    read("assets/generated/v1-routes.js").replaceAll("export ", "") +
    part("function bindDelegateLaunch()", "function setDelegationMode(")
      .replace('const { V1_ROUTES } = await import("./assets/generated/v1-routes.js");', "") +
    part('$("settingsAlwaysDelegate").addEventListener', '$("settingsAutoDelegateToggle").addEventListener'), context);
  for (const on of [true, false]) {
    $("settingsAlwaysDelegate").click();
    await vm.runInContext("_delSyncQueue", context);
    assert.equal(state.delegation.always, on);
    assert.deepEqual(calls.at(-1), ["/v1/toggles", { auto_delegation: { always_delegate: on } }]);
  }
  $("manualDelegate").open = true;
  await new Promise(resolve => setTimeout(resolve, 20));
  const target = $("delegateTarget");
  assert.ok(target.querySelector('[value="raw_cli"]').disabled);
  assert.equal(target.querySelector('[value="gemini"], [value="antigravity"]'), null);
  target.value = "studio";
  target.dispatchEvent(new window.Event("change"));
  $("delegateParent").value = "parent";
  $("delegateTask").value = "Read this";
  $("delegateLaunch").click();
  assert.deepEqual(calls.at(-1), ["/v1/delegates", { parent_thread_id: "parent", provider: "studio",
    model: "tiny", prompt: "Read this", text_only: true, permission_mode: "read_only" }]);
});

test("Always Delegate omits inferred Web effort and preserves explicit pins", () => {
  const field = part("effort: threadEffort.effort &&", "mode: (document.documentElement");
  const state = { delegation: { enabled: true, always: true } };
  const sel = { provider: "Auto", model: "Auto", effort: "Auto", resolvedEffort: "Medium" };
  let threadEffort;
  const send = () => JSON.parse(vm.runInNewContext("JSON.stringify({" + field + "})",
    { sel, state, threadEffort: threadEffort || { effort: sel.effort, saved: false } }));
  for (const routed of [true, false]) {
    sel.routed = routed;
    assert.deepEqual(send(), {});
  }
  sel.effort = "High";
  assert.deepEqual(send(), { effort: "High" });
  state.delegation.always = false;
  sel.effort = "Auto";
  sel.routed = true;
  assert.deepEqual(send(), { effort: "Medium" });
  threadEffort = { effort: "Auto", saved: true };
  assert.deepEqual(send(), { effort: "Auto" }, "a saved thread level beats the route's own");
});

test("failed delegation save reverts Settings and Composer to last confirmed daemon mode", async () => {
  const saved = { enabled: true, mode: "smart", agent_count: "4", max_streams: "8", always_delegate: false };
  let failPatch = false;
  const badge = { textContent: "", classList: { toggle() {} } };
  const ls = new Map();
  const state = { delegation: {} };
  const routing = {};
  const ctx = vm.createContext({
    $: id => (id === "settingsDelegationSyncTag" ? badge : null),
    window: { __fwPromptRouting: routing },
    localStorage: { setItem: (k, v) => ls.set(k, v), getItem: k => ls.get(k) },
    state,
    DELEGATION_MODES: { off: { label: "Off", short: "Off" }, smart: { label: "Smart", short: "Smart" }, full: { label: "Full", short: "Full" } },
    renderDelegation() {}, renderOverviewStatus() {}, savePass3State() {}, renderUnderTheHoodCard() {}, showToast() {},
    async fetch(_url, init) {
      if (init.method === "PATCH") {
        if (failPatch) return Response.json({ error: "unavailable" }, { status: 503 });
        Object.assign(saved, JSON.parse(init.body).auto_delegation);
      }
      return Response.json({ ok: true, toggles: { auto_delegation: saved } });
    },
  });
  vm.runInContext([
    part("function normalizeAgentCount(", "const ENCRYPTION_META"),
    part("function normalizeStreams(", "function savePass3State("),
    part("let _delSyncQueue =", "function setDelegationMode("),
    part("function setDelegationMode(", "function setDelegationEnabled("),
  ].join("\n"), ctx);

  // Without prior confirmation, failure stays "Local only" without reverting.
  failPatch = true;
  ctx.setDelegationMode("full", true);
  await vm.runInContext("_delSyncQueue", ctx);
  assert.equal(badge.textContent, "Local only");
  assert.equal(state.delegation.mode, "full");

  // After daemon confirms "smart", a subsequent failed save reverts state, localStorage, and prompt routing.
  failPatch = false;
  await ctx.hydrateDelegationFromDaemon();
  assert.equal(state.delegation.mode, "smart");
  assert.equal(ls.get("fw_orch_delegate_mode_v1"), "smart");
  assert.equal(routing.delegateMode, "smart");

  failPatch = true;
  ctx.setDelegationMode("off", true);
  assert.equal(state.delegation.mode, "off");
  await vm.runInContext("_delSyncQueue", ctx);
  assert.equal(badge.textContent, "Reverted");
  assert.equal(state.delegation.mode, "smart");
  assert.equal(state.delegation.enabled, true);
  assert.equal(ls.get("fw_orch_delegate_mode_v1"), "smart");
  assert.equal(routing.delegateMode, "smart");
});
