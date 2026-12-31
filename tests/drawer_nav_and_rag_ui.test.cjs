const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("./support/web_page.cjs").dashboardPage().replace(/\r\n/g, "\n");

function section(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i + start.length);
  assert.ok(i >= 0 && j > i, start);
  return html.slice(i, j);
}

function loadThreadHarness(activeTab) {
  const src = require("./chat_thread_selection.cjs")(html) + section("async function loadThread(", "\n  }\n", ).replace(/\r/g, "") + "\n  }\n";
  const events = [];
  const window = { switchTab: tab => events.push("switchTab:" + tab) };
  const noop = () => {};
  const ctx = vm.createContext({
    window,
    document: { getElementById: id => id === "tab-overview"
      ? { classList: { contains: () => activeTab === "chats" } } : null },
    MAIN_CONSOLE_ID: "main-console", activeThreadId: "main-console", localThreadsCache: new Map(),
    allThreads: [], isDockedOrch: false, orchStream: null, streamEl: { textContent: "" },
    titleEl: null, orchTitleEl: null, srcTagEl: null,
    setDrawerOpen: open => events.push("drawer:" + open),
    saveMainConsoleSnapshot: noop, renderThreadList: noop, restoreMainConsoleView: noop,
    reattachWorkingTurn: noop, openScheduleAsThread: noop, refreshNativeT3: noop,
    fetch: async () => { throw new Error("offline"); },
    console
  });
  vm.runInContext(src + "\nthis.loadThread = loadThread;", ctx);
  return { ctx, events, load: (...args) => ctx.loadThread(...args).catch(() => {}) };
}

test("drawer click on Main Console from another tab switches to Chats and closes the drawer", async () => {
  for (const tab of ["fleet", "monitor", "rag"]) {
    const h = loadThreadHarness(tab);
    await h.load("main-console"); // already the active thread: used to early-return without navigating
    assert.deepEqual(h.events, ["switchTab:chats", "drawer:false"], tab);
  }
});

test("drawer click on a chat thread from another tab switches to Chats first", async () => {
  for (const tab of ["fleet", "monitor"]) {
    const h = loadThreadHarness(tab);
    await h.load("thr_123");
    assert.equal(h.events[0], "switchTab:chats", tab);
    assert.ok(h.events.includes("drawer:false"));
  }
});

test("already on Chats does not re-switch, and silent background loads never hijack the tab", async () => {
  const onChats = loadThreadHarness("chats");
  await onChats.load("main-console");
  assert.deepEqual(onChats.events, ["drawer:false"]);
  const silent = loadThreadHarness("fleet");
  await silent.load("main-console", null, null, { silent: true });
  assert.ok(!silent.events.some(e => e.startsWith("switchTab")));
  assert.match(html, /loadThread\(MAIN_CONSOLE_ID, null, null, \{ silent: true \}\)/);
  await loadThreadHarness("fleet").load("");
});

test("Vector collections become stacked mobile cards without horizontal clipping", () => {
  const waveCss = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/assets/styles/wave-abc-logo-a.css"), "utf8").replace(/\r\n/g, "\n");
  const start = waveCss.indexOf("/* Vector collections: table on desktop");
  const end = waveCss.indexOf(".fw-wave-status.is-ok", start);
  assert.ok(start >= 0 && end > start, "vector collections CSS");
  const css = waveCss.slice(start, end);
  assert.match(css, /@media \(max-width: 720px\)/);
  const mobile = css.slice(css.indexOf("@media"));
  assert.match(mobile, /\.fw-vc-table thead \{ display: none; \}/);
  assert.match(mobile, /tr\.fw-vc-row \{\s*display: grid/);
  assert.match(mobile, /\.fw-vc-wrap \{ overflow: visible/);
  assert.match(mobile, /td\.fw-vc-actions \.mini-btn \{ flex: 1 1 calc\(50% - 6px\)/);
  assert.match(mobile, /attr\(data-label\)/);
  assert.match(css, /\.fw-vc-actions \{ display: flex; flex-wrap: wrap/);
  assert.match(html, /<div class="fw-vc-wrap">/);
  assert.match(html, /cell\.dataset\.label = info\.label/);
});

test("Context windows card is never an empty shell", async () => {
  const card = section('<details class="panel" id="fwWindows">', "</details>");
  assert.match(card, /<fieldset class="fw-cw-fields" disabled hidden>/);
  assert.match(card, /<output [^>]*role="status"[^>]*>Open this card to load context window settings\./);
  assert.match(card, /Auto-Clear &gt; Auto-Compact/);
  const src = section("  function bindContextWindows(", "  function bindPersonalRagSettings(");
  assert.match(src, /fields\.hidden = !data/);
  assert.match(src, /Loading context window settings/);
  // Daemon without /v1/context-policy: controls stay hidden and the status explains why.
  class El { constructor() { this.children = []; this.dataset = {}; } append() {} querySelectorAll() { return []; } }
  const nodes = Object.fromEntries(["form", "fieldset", "output", "select", "[data-add]", "[data-reload]",
    "[data-profiles]", "[data-global]"].map(k => [k, new El()]));
  const panel = { querySelector: k => nodes[k], addEventListener() {} };
  vm.runInNewContext(src + "bindContextWindows()", {
    document: { getElementById: () => panel },
    apiJsonLive: async () => ({ ok: false, status: 404, data: null })
  });
  await nodes["[data-reload]"].onclick();
  assert.equal(nodes.fieldset.hidden, true);
  assert.match(nodes.output.textContent, /Could not load or save context windows/);
});

test("saving Personal RAG on enables a disabled personal collection, best effort", async () => {
  const src = section("  // Enable or disable one collection", "  function windowUpdate(") +
    section("  function bindPersonalRagSettings(", "  function bindStandingGrants(");
  const run = async (collectionsRes, post) => {
    const posts = [];
    const el = () => ({ addEventListener(n, f) { this[n] = f; }, value: "", checked: true });
    const nodes = { fwPersonalRag: el(), fwPersonalRagForm: el(), fwPersonalRagEnabled: el(), fwPersonalRagRoots: el(),
      fwPersonalRagExcluded: el(), fwPersonalRagSave: el(), fwPersonalRagLoad: el(), fwPersonalRagStatus: el() };
    const messages = [];
    vm.runInNewContext(src + "bindPersonalRagSettings()", {
      window: {}, document: { getElementById: id => nodes[id] },
      setStatus: (_n, msg) => messages.push(msg),
      apiJsonLive: async path => path === "/v1/rag/policy"
        ? { ok: true, data: { policy: { pc_indexing_enabled: false, pc_roots: [], excluded_paths: [] } } }
        : collectionsRes(),
      apiJson: async (path, init) => { posts.push(JSON.parse(init.body)); return post(); },
      putSettings: async (_p, update) => ({ ok: true, data: { policy: update } })
    });
    await nodes.fwPersonalRagLoad.click();
    nodes.fwPersonalRagEnabled.checked = true;
    await nodes.fwPersonalRagForm.submit({ preventDefault() {} });
    return { posts, messages };
  };
  const rows = { ok: true, data: { collections: [
    { project_id: "p1", domain: "personal", id: null, name: "Personal", enabled: false },
    { project_id: "p1", domain: "docs", id: null, name: "Docs", enabled: false },
    { project_id: "p2", domain: "personal", id: "x", name: "Other", enabled: true }] } };
  const ok = await run(async () => rows, async () => ({ ok: true, data: { ok: true } }));
  assert.deepEqual(ok.posts, [{ action: "configure", collection: {
    key: { project_id: "p1", domain: "personal", id: null }, name: "Personal", enabled: true } }]);
  assert.ok(ok.messages.some(m => /Personal vector collection enabled/.test(m)));
  // Older daemon: collections endpoint missing or throwing must not break the save.
  const missing = await run(async () => ({ ok: false, status: 404, data: null }), async () => ({ ok: false }));
  assert.deepEqual(missing.posts, []);
  assert.ok(missing.messages.includes("Personal RAG settings saved."));
  const broken = await run(async () => { throw new Error("boom"); }, async () => ({ ok: false }));
  assert.ok(broken.messages.includes("Personal RAG settings saved."));
});

test("palette resolves every setting at open time and runs legacy routes, drawer and density commands", async t => {
  const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
  const dom = new JSDOM('<button aria-controls="fwCmdPalette" id="cmd"></button>' +
    '<span id="demoBrandBadge"></span><button id="liveRefreshBtn"></button>' +
    '<button id="openGlossaryBtn"></button><div id="settingsSheetBody">' +
    '<div class="setting-group"><div class="setting-group-label">Font Size</div></div></div>',
    { runScripts: "outside-only", url: "https://localhost" });
  const w = dom.window;
  t.after(() => w.close());
  w.HTMLElement.prototype.scrollIntoView = () => {};
  const load = file => w.eval(require("node:fs").readFileSync(require.resolve("../web/assets/" + file + ".js"), "utf8"));
  const calls = [];
  w.switchTab = tab => calls.push(tab);
  w.__fwOpenRightDrawer = tab => calls.push(tab);
  w.fwOpenJsonInspector = () => calls.push("json");
  w.fwOpenSettings = () => calls.push("settings");
  w.openGlossaryBtn.onclick = () => calls.push("guide");
  load("slash_score");
  load("command_palette");
  load("settings_sections");
  load("settings_persistence_bridge");
  w.localStorage.setItem("fw.settings.density", JSON.stringify("compact"));
  w.document.dispatchEvent(new w.Event("DOMContentLoaded"));
  await Promise.resolve();
  assert.equal(w.document.documentElement.dataset.fwDensity, "compact");
  const press = (key, opts) => w.document.dispatchEvent(new w.KeyboardEvent("keydown", { key, bubbles: true, ...opts }));
  function search(query) {
    if (w.fwCmdPalette.hidden) press("k", { metaKey: true });
    w.fwCmdInput.value = query;
    w.fwCmdInput.dispatchEvent(new w.Event("input"));
    return [...w.fwCmdList.querySelectorAll("button")];
  }
  let refreshes = 0;
  w.liveRefreshBtn.onclick = () => refreshes++;
  w.demoBrandBadge.click();
  w.demoBrandBadge.dispatchEvent(new w.KeyboardEvent("keydown", { key: "Enter" }));
  assert.equal(refreshes, 2);
  w.cmd.click();
  assert.equal(w.fwCmdPalette.hidden, false);
  assert.deepEqual(search("").slice(0, 4).map(b => b.firstChild.textContent),
    ["Go to Now", "Go to Chat", "Go to Work", "Go to System"]);
  const titles = Object.values(w.fwSettingsSections.CATEGORIES).flat();
  assert.deepEqual(search("Settings → ").map(b => b.firstChild.textContent).filter(x => x.startsWith("Settings → ")),
    titles.map(title => "Settings → " + title));
  for (const query of ["home", "chats", "quotas", "monitor", "fleet", "constellation",
    "Open Orbit Map", "Open Inbox", "Inspect JSON", "Open Guide", "Toggle Density", "Font Size"]) {
    search(query)[0].click();
  }
  assert.deepEqual(calls, ["home", "chats", "work", "monitor", "fleet", "constellation",
    "constellation", "inbox", "json", "guide", "settings"]);
  assert.equal(w.document.activeElement.textContent, "Font Size");
  assert.equal(w.document.documentElement.dataset.fwDensity, "comfortable");
  assert.equal(JSON.parse(w.localStorage.getItem("fw.settings.density")), "comfortable");
});
