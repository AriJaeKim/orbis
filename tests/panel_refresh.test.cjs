const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { createRequire } = require("node:module");
const { JSDOM } = createRequire(require.resolve("../desktop/package.json"))("jsdom");
const html = require("node:fs").readFileSync(require.resolve("../web/index.html"), "utf8");
const scripts = [...html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)];
const section = (start, end) => {
  const i = html.indexOf(start), j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return html.slice(i, j);
};
const reads = section("async function fwTimedRequest", "function fwOnReconnect");
const reply = (data, tag) => ({ ok: true, json: async () => data, headers: { get: () => tag } });

test("parse every inline script and data block", t => {
  for (const [, attrs, body] of scripts) {
    if (/application\/ld\+json|importmap/.test(attrs)) JSON.parse(body);
    else new vm.Script(body, { filename: attrs || "inline" });
  }
  t.diagnostic("parsed " + scripts.length + " blocks");
});

function drawers(t, fetch) {
  const dom = new JSDOM('<main id="orchPage"><div class="orch-top-actions"></div></main>', {
    runScripts: "outside-only"
  });
  t.after(() => dom.window.close());
  dom.window.fetch = fetch;
  dom.window.eval(reads + scripts.find(([, attr]) => attr.includes("fwMainChatT3DrawersScript"))[2]);
  return dom.window;
}

test("Files joins reads, preserves unchanged rows and ignores late navigation", async t => {
  const requests = [];
  const win = drawers(t, url => new Promise(resolve => requests.push({ url, resolve })));
  const tree = root => reply({ ok: true, roots: ["a", "b"], root, path: "", entries: [{ name: root, path: root, type: "dir" }] });
  const list = win.document.getElementById("orchFilesList");
  const first = win.__fwLoadRightFiles(), joined = win.__fwLoadRightFiles();
  assert.match(list.textContent, /Loading/);
  assert.equal(requests.length, 1);
  requests[0].resolve(tree("a"));
  await Promise.all([first, joined]);
  const row = list.firstElementChild;
  assert.match(row.textContent, /a\//);
  const refresh = win.__fwLoadRightFiles();
  assert.equal(list.firstElementChild, row);
  requests[1].resolve(tree("a"));
  await refresh;
  assert.equal(list.firstElementChild, row);
  const late = win.__fwLoadRightFiles();
  const select = win.document.getElementById("orchFilesRoot");
  select.value = "b";
  select.dispatchEvent(new win.Event("change"));
  requests[3].resolve(tree("b"));
  await new Promise(resolve => setImmediate(resolve));
  requests[2].resolve(tree("a"));
  await late;
  assert.match(list.textContent, /b\//);
});

test("Git shows the shell, starts both requests, and retains unchanged cards", async t => {
  const requests = [];
  const win = drawers(t, async url => {
    requests.push(url);
    return reply(url === "/v1/live" ? { open_prs: [], worktrees: [] } : { ok: true, branch: "dev" });
  });
  const panel = win.document.getElementById("orchGitBody");
  const first = win.__fwLoadRightGit(), joined = win.__fwLoadRightGit();
  assert.match(panel.textContent, /Loading/);
  assert.deepEqual(requests, ["/v1/workspace/git?root=", "/v1/live"]);
  await Promise.all([first, joined]);
  const card = panel.querySelector(".orch-t3-card");
  assert.match(card.textContent, /dev/);
  await win.__fwLoadRightGit();
  assert.equal(panel.querySelector(".orch-t3-card"), card);
});

test("Settings opens before customization and skips work after close", () => {
  const events = [], frames = [], tasks = [];
  let opened = false;
  const ctx = vm.createContext({
    window: { requestAnimationFrame: f => frames.push(f) }, setTimeout: f => tasks.push(f),
    resetSettingsSheetTransform() {}, switchSettingsPage() {}, state: {}, closeSettings() {},
    openExclusiveDrawer() { opened = true; events.push("open"); },
    $: () => ({ focus() {}, classList: { contains: () => opened } }),
    renderCustomizeModal: () => events.push("customize"),
    renderCoreConnect: () => events.push("core"), renderCompanionWidget: () => events.push("widget")
  });
  vm.runInContext(reads + section("let settingsOpenId", "let orbitSettingsHighlightTimer"), ctx);
  ctx.openSettings();
  frames.shift()();
  assert.deepEqual(events, ["open"]);
  opened = false;
  tasks.shift()();
  assert.deepEqual(events, ["open"]);
  ctx.openSettings();
  frames.shift()();
  tasks.shift()();
  assert.deepEqual(events, ["open", "open", "customize", "core", "widget"]);
});

test("inspector coalesces both reads, skips matching versions and handles partial failure", async () => {
  let calls = 0, renders = 0, fail = false;
  const ctx = vm.createContext({
    AbortController, setTimeout, clearTimeout, dlg: { open: true }, meta: {},
    body: { firstChild: {}, querySelector: () => true }, currentDetailId: null, threadLoadSequence: 0,
    collectAgentRows: (threads, delegates) => threads.concat(delegates),
    renderTree: () => renders++, agentStatus: () => "working",
    async fetch(url) {
      calls++;
      if (url.includes("threads")) {
        if (fail) throw new Error("offline");
        return reply({ threads: [{ id: "t" }] }, "one");
      }
      return reply({ delegates: [{ id: "child", parent_thread_id: "t" }] });
    }
  });
  const title = section("function deriveDelegateTitle(", "function deriveDelegateEffort(");
  vm.runInContext(reads + title + section("let inspectorVersion;", 'dlg.addEventListener("close"'), ctx);
  await Promise.all([ctx.loadThreads(), ctx.loadThreads()]);
  assert.equal(calls, 2);
  assert.equal(ctx.currentThreads[0].children[0].id, "child");
  assert.equal(ctx.currentThreads[0].children[0].title, "child");
  await ctx.loadThreads();
  assert.equal(renders, 1);
  fail = true;
  await ctx.loadThreads();
  assert.equal(ctx.agents[0].id, "child");
  assert.equal(renders, 2);
});

test("Projects shares overlapping sync and only rebuilds when the revision changes", async () => {
  let renders = 0, reads = 0, revision = 1;
  const ctx = vm.createContext({
    connected: true, projects: [{ id: "p", revision }], activeProjectId: null, dirty: new Set(),
    roots: [], snapshots: new Map(), projectRecord: p => p, serialize: f => Promise.resolve().then(f),
    async requestProject() { reads++; return { projects: [{ id: "p", revision }] }; },
    renderAll() { renders++; }, cacheProjects() {}
  });
  vm.runInContext(section("let projectSync = null;", "async function addProject(raw)"), ctx);
  await Promise.all([ctx.syncProjects(), ctx.syncProjects()]);
  assert.equal(reads, 1);
  assert.equal(renders, 0);
  revision++;
  await ctx.syncProjects();
  assert.equal(renders, 1);
  assert.equal(ctx.projects[0].revision, 2);
});

test("Subs paints a placeholder before work, and ignores a superseded open", () => {
  const frames = [], events = [];
  const ctx = vm.createContext({
    window: {}, MAIN_CONSOLE_ID: "main", activeThreadId: "main", allThreads: [], localThreadsCache: new Map(),
    isDockedOrch: false, streamEl: {}, titleEl: {}, srcTagEl: {}, orchTitleEl: {}, DELEGATE_LIST_LIMIT: 500,
    fwAfterPaint: f => frames.push(f), setDrawerOpen() {}, saveMainConsoleSnapshot() {},
    renderThreadList: () => events.push("threads"), renderSubsConsoleStream: () => events.push("subs"),
    pollChatList: () => events.push("poll")
  });
  vm.runInContext(require("./chat_thread_selection.cjs")(html) + section("async function loadThread(", 'if (String(tid).startsWith("schedule:"))') + "}", ctx);
  ctx.loadThread("subs-console");
  assert.match(ctx.streamEl.textContent, /Loading/);
  assert.deepEqual(events, []);
  ctx.activeThreadId = "elsewhere";
  frames.shift()();
  assert.deepEqual(events, []);
  ctx.loadThread("subs-console");
  frames.shift()();
  assert.deepEqual(events, ["poll", "subs", "threads"]);
});

test("a read started after delegate cancel never joins the pre-cancel in-flight response", async () => {
  const requests = [];
  const ctx = vm.createContext({
    AbortController, setTimeout, clearTimeout, window: {},
    fetch: (url) => new Promise(resolve => requests.push({ url, resolve }))
  });
  vm.runInContext(reads + "this.read = fwPanelRead; this.invalidate = fwPanelReadsInvalidate;", ctx);
  const url = "/v1/delegates?limit=500";
  const before = ctx.read(url), joined = ctx.read(url);
  assert.equal(requests.length, 1);
  // Successful cancel (see the Stop handler) invalidates in-flight reads.
  ctx.invalidate();
  const after = ctx.read(url);
  assert.equal(requests.length, 2);
  assert.notEqual(after, before);
  requests[1].resolve(reply({ delegates: [{ id: "d", status: "cancelled" }] }));
  requests[0].resolve(reply({ delegates: [{ id: "d", status: "working" }] }));
  assert.equal((await after).data.delegates[0].status, "cancelled");
  assert.equal((await before).data.delegates[0].status, "working");
  assert.equal(await joined, await before);
  // The stale promise settling must not evict the newer entry's slot, and prefix scoping works.
  const again = ctx.read(url);
  await after;
  assert.equal(requests.length, 3);
  ctx.invalidate("/v1/live");
  assert.equal(ctx.read(url), again);
  assert.equal(requests.length, 3);
  requests[2].resolve(reply({ delegates: [] }));
  await again;
  assert.match(html, /\/cancel"[\s\S]{0,700}?Stop failed"\);\s*fwPanelReadsInvalidate\(\);/);
});
