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

test("quota subtitle uses the displayed meters through a raw background refresh", () => {
  const elements = {};
  const state = { providers: [
    { id: "claude", win5h: 0 }, { id: "codex", win7d: 2 }, { id: "gemini", win7d: 95.6 }
  ], maximizeUsage: { enabled: true, modules: { spillover: true } } };
  const ctx = vm.createContext({ state, liveData: { providers: { claude: {} } },
    MAX_USAGE_LEVERS: [{ key: "spillover", gain: 1 }], $: id => elements[id] ??= {} });
  vm.runInContext(section("function fmtPctOrUnknown(", "function buildLiveProviders(") +
    section("function cloudQuota(", "function setMaxUsageEnabled("), ctx);
  ctx.syncTimelineQuotaSummary();
  const pill = elements.timelineQuotaSummaryPill;
  const sub = elements.timelineQuotaSummarySub;
  assert.equal(pill.textContent, "Claude 0% · Codex 2% · Gemini 95.6%");
  assert.match(sub.textContent, /Codex active \(2%\).*Claude active \(0%\).*Gemini active \(95.6%\)/);
  state.providers[1].unknown = true;
  state.providers[2] = { id: "gemini", win5h: 23 };
  ctx.syncTimelineQuotaSummary();
  assert.equal(pill.textContent, "Claude 0% · Codex Unknown · Gemini 23%");
  assert.equal(ctx.computeMaxUsageProjection().unknownProviders.map(p => p.name).join(), "Codex");
  state.providers[0].win5h = null;
  state.providers[2].win5h = NaN;
  ctx.syncTimelineQuotaSummary();
  assert.match(sub.textContent, /All cloud readings unknown/);
  assert.doesNotMatch(pill.textContent, /0%/);
});

test("Qwen4 shows independent host and commit measurements and keeps port in footer", () => {
  const ctx = vm.createContext({ state: { providers: [] }, fmtClockShort: () => "" });
  const start = html.indexOf("function buildLiveProviders(");
  const body = html.slice(html.indexOf("    const provs = (data && data.providers)", start), html.indexOf("  function buildLiveInbox(", start));
  vm.runInContext(section("function fmtPctOrUnknown(", "function buildLiveProviders(") + "function cards(data) {" + body, ctx);
  for (const commit_pct of [82.6, null]) {
    const q = ctx.cards({ hardware: { ram: { used_pct: 81.8, commit_pct } },
      services: { qwen4_local: { up: true, latency_ms: 7 } } }).find(p => p.id === "qwen4");
    assert.deepEqual([q.short, q.win5h, q.bar2Label, q.win7d], ["Host RAM", 81.8, "Commit RAM", commit_pct]);
    assert.equal(q.remainingText, "UP :8096 · 7ms");
  }
});

function nativeChat(fetch) {
  const stream = { children: [], appendChild(node) { this.children.push(node); } };
  const ctx = vm.createContext({
    fetch, window: {}, activeThreadId: null, MAIN_CONSOLE_ID: "main-console",
    allThreads: [], titleEl: {}, orchTitleEl: {}, srcTagEl: {}, isDockedOrch: true, orchStream: stream,
    document: { getElementById() {}, createElement: () => ({ dataset: {}, append(...children) { this.children = children; } }) },
    $: () => ctx.inline, renderThreadList() {}, saveMainConsoleSnapshot() {}, restoreMainConsoleView() {}, setDrawerOpen() {},
    esc: String, isMainConsoleThread: () => false, draft: {}, inline: {}, updateGoalClarity() {}
  });
  vm.runInContext(section("const T3_ROOT =", "function t3List(") +
    section("let nativeT3 =", "window.__fwLoadChatThread =") +
    section("async function submitComposer(", "    if (!(submitOpts && submitOpts.skipNlRoute)") +
    "throw Error('Unexpected overview dispatch'); }" +
    "async function submit() {" + section("let message = draft.value.trim();", "// With Ad-Hoc on") +
    "throw Error('Unexpected local dispatch'); }", ctx);
  return ctx;
}

test("native composer reads and replies to the same encoded T3 thread", async () => {
  const requests = [];
  const ctx = nativeChat(async (url, init) => {
    requests.push({ url, init });
    return { ok: true, json: async () => ({ messages: [{ role: "assistant", content: "Done", truncated: true }] }) };
  });
  await ctx.loadThread("t3:a/b", null, { id: "a/b", title: "Work" });
  assert.equal(ctx.orchTitleEl.textContent, "Work");
  assert.equal(ctx.orchStream.children[0].dataset.rawMessage, "Done [truncated]");
  ctx.draft.value = "Continue";
  await ctx.submit();
  const path = "/v1/integrations/t3/threads/a%2Fb";
  assert.equal(requests[0].url, path);
  assert.equal(requests[1].url, path + "/send");
  assert.equal(requests[1].init.method, "POST");
  assert.deepEqual(JSON.parse(requests[1].init.body), { message: "Continue" });
  assert.equal(ctx.draft.value, "");
  await ctx.loadThread("main-console");
  assert.equal(ctx.window.__fwCurrentT3(), null);
});

test("a late T3 transcript cannot replace the main console", async () => {
  let finish;
  const ctx = nativeChat(() => new Promise(resolve => { finish = resolve; }));
  const pending = ctx.loadThread("t3:late", null, { id: "late" });
  await ctx.loadThread("main-console");
  finish({ ok: true, json: async () => ({ messages: [{ content: "late" }] }) });
  await pending;
  assert.equal(ctx.orchStream.children.length, 0);
});

test("overview replies retain the draft on unconfirmed T3 delivery", async () => {
  const ctx = nativeChat(async (url, init) => {
    if (init.method === "POST") throw Error("disconnected");
    return { ok: true, json: async () => ({ messages: [] }) };
  });
  let warning;
  ctx.window.alert = text => { warning = text; };
  await ctx.loadThread("t3:work", null, { id: "work" });
  ctx.inline.value = "Continue";
  assert.equal((await ctx.submitComposer()).ok, false);
  assert.equal(ctx.inline.value, "Continue");
  assert.match(warning, /unconfirmed/);
});
