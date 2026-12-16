const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const path = require("node:path");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const read = file => fs.readFileSync(path.join(__dirname, "../web", file), "utf8");
const html = read("index.html").replaceAll("\r\n", "\n");
function section(a, b) {
  const start = html.indexOf(a), end = html.indexOf(b, start);
  assert.ok(start >= 0 && end > start, a);
  return html.slice(start, end);
}
const tick = () => new Promise(resolve => setImmediate(resolve));
const reply = (data, status = 200) => ({ ok: status < 400, status, json: async () => data });
function dom(t, source = "") {
  const { window } = new JSDOM(source, { url: "http://test.invalid", runScripts: "outside-only" });
  t.after(() => window.close());
  return window;
}

test("enabled accent labels and composited state badges reach 4.5 in both themes", () => {
  function ratio(a, b) {
    function luminance(hex) {
      const [r, g, b] = hex.slice(1).match(/../g).map(x => parseInt(x, 16) / 255)
        .map(c => c <= .04045 ? c / 12.92 : ((c + .055) / 1.055) ** 2.4);
      return .2126 * r + .7152 * g + .0722 * b;
    }
    const x = luminance(a), y = luminance(b);
    return (Math.max(x, y) + .05) / (Math.min(x, y) + .05);
  }
  const ink = new Function("themeObj", "contrastRatio", section("const accentInk = contrastRatio", 's.setProperty("--bg", themeObj.bg)') + "return accentInk;");
  for (const accent of ["#5a8dee", "#225ce0", "#8ab4f8", "#777777", "#757575", "#000000", "#eeeeee"]) {
    assert.ok(ratio(ink({ accent }, ratio), accent) >= 4.5, accent);
  }
  const css = read("assets/styles/visual-consistency-sweep.css");
  const colors = [...css.matchAll(/--status-(good|warning|info|danger): (#[a-f0-9]{6})/gi)];
  assert.equal(colors.length, 8);
  for (const [i, [, kind, ink]] of colors.entries()) {
    const tint = { good: [16,185,129], warning: [245,158,11], info: [56,189,248], danger: [230,65,80] }[kind];
    const base = i < 4 ? [24,28,36] : [240,244,249];
    const alpha = kind === "danger" ? .12 : .14;
    const fill = "#" + base.map((v,k) => Math.round(v*(1-alpha)+tint[k]*alpha).toString(16).padStart(2,"0")).join("");
    assert.ok(ratio(ink, fill) >= 4.5, kind + " on " + fill);
  }
});

test("narrow panes retain commands, Git metadata, project titles, Advanced and keyboard focus", () => {
  const css = read("assets/styles/visual-consistency-sweep.css");
  const wrap = css.slice(css.indexOf("#fwShBody .setting-row"), css.indexOf("#fwShBody .setting-row > .setting-desc"));
  for (const name of ["#fwShBody", ".orch-t3-meta", ".fw-proj-name", ".fw-chats-thread-meta", "#fleetWorktreesList"]) {
    assert.ok(wrap.includes(name));
  }
  assert.match(wrap, /min-width: 0;[\s\S]*overflow-wrap: anywhere/);
  for (const file of ["routing-rules-glass", "projects-overhaul", "wave4-layout"]) {
    assert.doesNotMatch(read("assets/styles/" + file + ".css"), /minmax\((290|300|340)px/);
  }
  assert.match(html, /column\.append\(adv\)/);
  assert.match(css, /#newAdvancedOverview \{[^}]*max-height: 35dvh/);
  assert.match(css, /#fwCmdInput:focus-visible \{[^}]*outline: 2px solid/);
  assert.match(html, /e.target === row && \(e.key === "Enter"/);
});

test("offline queue retains operation identity until acknowledgement and never redirects or auto-replays failures", async () => {
  const snapshot = { thread: "A", route: "project-1" }, calls = [], queue = [], sent = [];
  const gate = Promise.withResolvers();
  const window = { __fwComposerSnapshot: () => snapshot, __fwOrchDispatchPrompt: async (text, opts) => {
    calls.push(opts);
    if (calls.length === 1) return gate.promise;
    if (calls.length === 2) throw Error("lost");
    return { ok: true };
  }};
  vm.runInNewContext(section("function queueOfflinePrompt(message)", "function markEntryFlushed") +
    section("async function flushOfflineQueue()", "window.__fwFlushOfflinePrompts =") + "window.flush = flushOfflineQueue;", {
    window, offlineQueue: queue, flushingOffline: false, attachCancelButton() {}, renderOfflinePendingBubble() {},
    isConnectionOffline: () => false, markEntryFlushed: () => sent.push(true)
  });
  const item = window.__fwQueueOfflinePrompt("A");
  snapshot.thread = "B";
  await window.flush();
  snapshot.thread = "A";
  snapshot.route = "project-2";
  item.failed = "";
  await window.flush();
  assert.equal(calls.length, 0);
  snapshot.route = item.route;
  item.failed = "";
  const done = window.flush();
  await window.flush();
  assert.equal(calls.length, 1);
  assert.equal(sent.length, 0);
  assert.equal(queue[0], item);
  gate.resolve({ ok: false });
  await done;
  await window.flush();
  assert.equal(calls.length, 1);
  item.failed = "";
  await window.flush();
  assert.equal(queue.length, 1);
  assert.equal(sent.length, 0);
  item.failed = "";
  await window.flush();
  assert.ok(calls.every(c => c.promptId === item.id && c.queued));
  assert.equal(sent.length, 1);
  assert.equal(queue.length, 0);
});

test("queued follow-up leaves unsent text intact and pauses after a failed turn", async () => {
  const draft = { value: "B" }, item = { id: "op", text: "A" }, bucket = { items: [item] };
  const gate = Promise.withResolvers();
  const ctx = { draft, bucket: () => bucket, currentKey: () => "a", delivering: new Set(),
    persist() {}, refresh() {}, toast() {}, takeItem() { bucket.items.pop(); },
    window: { __fwActiveChatThreadId: "a", __fwOrchDispatchPrompt(text, options) {
      assert.equal(text, "A");
      assert.equal(options.targetThreadId, "a");
      return gate.promise;
    }}};
  vm.runInNewContext(section("async function runFollowUp(key, item)", "// Detached turns run outside"), ctx);
  const done = ctx.runFollowUp("a", item);
  assert.equal(bucket.items[0], item);
  gate.resolve({ ok: false });
  await done;
  assert.equal(bucket.items[0], item);
  assert.equal(bucket.paused, true);
  assert.equal(draft.value, "B");
});

for (const change of ["edit", "same text new revision", "attachments", "thread", "failure"]) {
  test("Clarify ignores obsolete completion after " + change, async t => {
    const w = dom(t, '<form id="orchForm"><textarea id="orchDraft">A</textarea></form><div id="orchStream"></div><i id="orchClarify" aria-checked="true"></i>');
    const gate = Promise.withResolvers();
    const snap = { attachments: [], thread: "a" };
    w.__fwComposerSnapshot = () => ({ ...snap });
    let calls = 0, submitted = 0;
    w.fetch = () => { ++calls; return gate.promise; };
    const script = read("assets/clarify_flow.js").replace('await import("./generated/v1-routes.js")', '({ V1_ROUTES: { postClarify: "/test" } })');
    w.eval(script);
    w.orchForm.addEventListener("submit", e => { e.preventDefault(); ++submitted; });
    w.orchForm.requestSubmit();
    w.orchForm.requestSubmit();
    if (change === "attachments") snap.attachments = [{}];
    else if (change === "thread") snap.thread = "b";
    else {
      w.orchDraft.value = change === "same text new revision" ? "A" : "B";
      w.orchDraft.dispatchEvent(new w.Event("input"));
    }
    gate.resolve(reply({ ok: true, questions: ["Question?"] }, change === "failure" ? 503 : 200));
    await tick();
    assert.equal(calls, 1);
    assert.equal(submitted, 0);
    assert.equal(w.orchStream.children.length, 0);
    assert.equal(w.orchDraft.value, ["edit","failure"].includes(change) ? "B" : "A");
  });
}

test("conflict copy preserves edits made while POST is outstanding", async () => {
  const local = { id: "a", revision: 1, name: "A", goal: "first" };
  const remote = { ...local, revision: 2, goal: "remote" };
  const gate = Promise.withResolvers(), writes = [];
  const ctx = { projects: [local], connected: true, dirty: new Set(["a"]), snapshots: new Map(),
    roots: [], activeProjectId: "a", projectRecord: p => p, window: {}, pending: Promise.resolve(),
    cacheProjects() {}, crypto: { randomUUID: () => "copy" }, renderAll() {},
    async requestProject(method, id, data) {
      if (method === "GET") return { projects: [remote] };
      writes.push([method, id, data.goal]);
      if (method === "POST") await gate.promise;
      return { project: { revision: method === "POST" ? 1 : 2 } };
    }};
  vm.runInNewContext(section("function serialize(job)", "async function addProject(raw)"), ctx);
  const sync = ctx.syncProjects();
  await tick();
  local.goal = "second";
  ctx.saveProjects();
  gate.resolve();
  await sync;
  await ctx.pending;
  assert.deepEqual(writes, [["POST","","first"], ["PATCH","proj-copy","second"]]);
  assert.equal(ctx.projects.find(p => p.id === "proj-copy").goal, "second");
  assert.equal(ctx.projects.find(p => p.id === "a").goal, "remote");
  assert.equal(ctx.dirty.size, 0);
});

test("pace controls preserve fractional values, serialize field patches and invalidate obsolete saves", async t => {
  const w = dom(t), jobs = new Map(), writes = [], gate = Promise.withResolvers();
  let seq = 0;
  const ctx = { root: w, isObj: v => !!v && typeof v === "object", isDemo: () => false, hashBase36: () => "id",
    ensureStyle() {}, describeResult: () => "Saved", clearTimeout: id => jobs.delete(id),
    setTimeout: fn => { jobs.set(++seq, fn); return seq; },
    postToggles: async payload => {
      writes.push({ ...payload.provider_pacing.codex });
      if (writes.length === 1) await gate.promise;
      return { ok: true, toggles: payload };
    }};
  vm.runInNewContext(section("function h(tag, attrs, kids)", "var STYLE_ID") +
    section("var PACING_PROVIDERS =", "var INSTALL ="), ctx);
  const view = ctx.mountProviderPacing(w.document.body, { codex: { mode: "slow", reserve_5h_pct: 75.5, hard_cap_pct: 85, max_streams: 2 } });
  assert.equal(view.getValue().codex.mode, "slow");
  const input = suffix => w.document.getElementById("fw4-pc-codex-id-" + suffix);
  assert.equal(input("r").value, "75.5");
  assert.equal(input("c").value, "85");
  const edit = (key, n) => { input(key).value = n; input(key).dispatchEvent(new w.Event("input")); };
  const flush = async () => { for (const fn of jobs.values()) fn(); jobs.clear(); await tick(); };
  edit("s", "3");
  await flush();
  edit("s", "4");
  await flush();
  assert.deepEqual(writes, [{ max_streams: 3 }]);
  gate.resolve();
  await tick();
  assert.deepEqual(writes[1], { max_streams: 4 });
  edit("c", "88");
  edit("c", "");
  await flush();
  assert.equal(writes.length, 2);
  assert.match(w.document.body.textContent, /Not saved/);
});

test("Safety asks before deleting and guards against a second activation across rerenders", async t => {
  const w = dom(t), document = w.document, gate = Promise.withResolvers();
  let allowed = false, count = 0;
  const panel = require("../web/assets/safety_hooks_panel.js").mount({
    document, autoLoad: false, confirm: msg => { assert.match(msg, /Timer A/); return allowed; },
    fetch: async (url, opts) => {
      if (opts.method === "DELETE") { ++count; return gate.promise; }
      return reply({ hook_timers: [{ id: "1", name: "Timer A", command: "x".repeat(200) }] });
    }
  });
  await panel.refreshAll();
  const remove = () => document.querySelector(".sh-danger");
  remove().click();
  await tick();
  assert.equal(count, 0);
  allowed = true;
  remove().click();
  panel.selectTab("hooks");
  assert.equal(remove().disabled, true);
  remove().click();
  await tick();
  assert.equal(count, 1);
  gate.resolve(reply({ error: "busy" }, 409));
  await tick();
  assert.equal(remove().disabled, false);
  assert.match(document.getElementById("fwShStatus").textContent, /Timer A.*busy/);
});

test("memory creation is exclusive, edits across Save, tab and refresh keep their SHA", async t => {
  const w = dom(t), document = w.document, gate = Promise.withResolvers(), writes = [];
  const panel = require("../web/assets/safety_hooks_panel.js").mount({
    document, autoLoad: false, fetch: async (url, opts) => {
      if (opts.method === "PUT") { writes.push(JSON.parse(opts.body)); return gate.promise; }
      return reply({ memory_files: [] });
    }
  });
  await panel.refreshAll();
  panel.selectTab("memory");
  const text = () => document.querySelector("#fwShBody textarea");
  const edit = value => { text().value = value; text().dispatchEvent(new w.Event("input")); };
  edit("first");
  text().form.requestSubmit();
  edit("second");
  panel.selectTab("hooks");
  await panel.refreshAll();
  panel.selectTab("memory");
  assert.equal(text().value, "second");
  gate.resolve(reply({ memory_file: { slot_key: "global__shared", content: "first", sha256: "abc" } }));
  await tick();
  assert.equal(text().value, "second");
  text().form.requestSubmit();
  assert.deepEqual(writes, [{ content: "first", create_only: true }, { content: "second", expected_sha256: "abc" }]);
});

test("Mesh discards pre-save reads, unwraps fallback toggles and rejects false success", async () => {
  const gate = Promise.withResolvers(), ctx = { window: {}, render() {} };
  const sharing = rag => ({ local_llms: true, rag, skills: true, services: true, updates: true, schedules: true });
  ctx.fetch = async (url, opts) => opts.method === "PATCH" ? reply({ ok: true, toggles: { fleet_sharing: sharing(false) } }) : gate.promise;
  vm.runInNewContext(section('const MOUNT_ID = "fwFleetMeshMount"', "function createToggleSwitch") +
    "state.confirmed = true; this.mesh = state;", ctx);
  const stale = ctx.refreshMesh();
  await ctx.patchSharing({}, s => s.rag = false);
  gate.resolve(reply({ peers: [], fleet_sharing: sharing(true) }));
  await stale;
  assert.equal(ctx.mesh.sharing.rag, false);
  ctx.fetch = async () => reply({ ok: false });
  await ctx.patchSharing({}, s => s.rag = true);
  assert.equal(ctx.mesh.sharing.rag, false);
  assert.ok(ctx.mesh.error);
  ctx.fetch = async url => url.endsWith("peers") ? reply({}, 404) : reply({ toggles: { fleet_sharing: sharing(false) } });
  await ctx.refreshMesh();
  assert.equal(ctx.mesh.confirmed, true);
  assert.equal(ctx.mesh.sharing.rag, false);
  ctx.fetch = async () => reply({}, 503);
  await ctx.refreshMesh();
  assert.equal(ctx.mesh.confirmed, false);
});

test("Monitor polls only while active, stops on exit and catches up once", async t => {
  const w = dom(t, "<section></section>");
  let ticks = 0, timers = 0;
  w.fwVisibleInterval = () => ++timers;
  w.fwStopInterval = () => --timers;
  Object.defineProperty(w.document, "hidden", { value: false });
  w.eval(read("assets/monitor_visibility_gate.js"));
  const host = w.document.querySelector("section");
  const stop = w.FwMonitorVisibilityGate.watchPanel(host, () => ticks++, 1000);
  assert.equal(ticks, 0);
  host.className = "is-active";
  await tick();
  host.classList.add("extra");
  await tick();
  assert.equal(timers, 1);
  assert.equal(ticks, 1);
  host.className = "";
  await tick();
  assert.equal(timers, 0);
  host.className = "is-active";
  await tick();
  assert.equal(ticks, 2);
  stop();
  assert.equal(timers, 0);
});

test("Ad-Hoc subscribers share in-flight and fresh reads but invalidate on mutation", async () => {
  let calls = 0;
  const ctx = { window: { __fwAdhocFetchEpoch: 1 }, fwTimedRequest: (_, run) => run(),
    fetch: async () => reply({ threads: [++calls] }) };
  vm.runInNewContext(section("let adhocSnapshot;", "function fwAfterPaint"), ctx);
  const first = ctx.fwReadAdhoc();
  assert.equal(ctx.fwReadAdhoc(), first);
  await first;
  assert.equal(ctx.fwReadAdhoc(), first);
  ++ctx.window.__fwAdhocFetchEpoch;
  assert.deepEqual((await ctx.fwReadAdhoc()).threads, [2]);
  assert.deepEqual((await ctx.fwReadAdhoc(true)).threads, [3]);
});

test("provider telemetry distinguishes first failure, known empty, hidden and cached", t => {
  const w = dom(t, '<span id="overviewProvidersCount"></span><div id="overviewProvidersGrid"></div>');
  let retries = 0;
  const ctx = { document: w.document, $: id => w.document.getElementById(id), fwDemoActive: () => false,
    liveData: null, liveFetchErr: null, liveUsingCachedSnapshot: false, liveLastOkMs: 10,
    formatCachedAgeLabel: () => "Cached 10s ago", state: { providers: [] }, fetchLive: () => retries++ };
  vm.runInNewContext(section("function renderOverviewProviders()", "const isPro = isProLikeMode") + "}", ctx);
  ctx.renderOverviewProviders();
  assert.match(w.overviewProvidersCount.textContent, /Connecting/);
  ctx.liveFetchErr = "503";
  ctx.renderOverviewProviders();
  assert.match(w.overviewProvidersGrid.textContent, /unavailable/i);
  w.overviewProvidersGrid.querySelector("button").click();
  assert.equal(retries, 1);
  ctx.liveFetchErr = null;
  ctx.liveData = {};
  ctx.renderOverviewProviders();
  assert.match(w.overviewProvidersCount.textContent, /None configured/);
  ctx.state.providers.push({ enabledOnOverview: false });
  ctx.renderOverviewProviders();
  assert.match(w.overviewProvidersCount.textContent, /All hidden/);
  ctx.liveFetchErr = "503";
  ctx.renderOverviewProviders();
  assert.match(w.overviewProvidersCount.textContent, /Cached 10s ago/);
});

test("a lost steer response tracks the operation without enqueuing an extra prompt", async () => {
  const tracked = [], submitted = [], fallback = [];
  const window = {
    __fwWorkingTurn: { promptId: "run", threadId: "a" },
    __fwSteerQueue: { trackSteer: (...args) => tracked.push(args), addFollowUp: (...args) => fallback.push(args) }
  };
  const ctx = {
    window, demo: false, addEntry: () => ({}), STEER_STATE_WAITING: "waiting", STEER_STATE_UNSENT: "unsent",
    fetch: async (url, options) => { submitted.push(JSON.parse(options.body)); throw new Error("connection dropped"); }
  };
  vm.runInNewContext(section("function steerActiveTurn(", "window.__fwOrchSteer ="), ctx);
  await ctx.steerActiveTurn("once", "queued_request");
  assert.deepEqual(submitted, [{ prompt_id: "run", message: "once", requestId: "queued_request" }]);
  assert.deepEqual(tracked, [["run","a","queued_request"]]);
  assert.equal(fallback.length, 0);
});

test("desktop navigation stacks when either side would collide and recenters when it fits", () => {
  const toggles = [], inner = { clientWidth: 788, classList: { toggle: (name, state) => toggles.push([name, state]) } };
  const header = { querySelector: q => ({
    ".header-inner": inner, ".brand": { scrollWidth: 310 },
    ".desktop-nav": { scrollWidth: 367 }, ".header-controls": { scrollWidth: 309 }
  }[q]), getBoundingClientRect: () => ({ height: 0 }) };
  const ctx = { document: { querySelector: () => header, body: { classList: { contains: () => false } } },
    window: { innerWidth: 1024 }, getComputedStyle: () => ({ columnGap: "12px", paddingLeft: "16px", paddingRight: "16px" }) };
  vm.runInNewContext(section("function syncDesktopHeaderClearance()", "\n  syncDesktopHeaderClearance();"), ctx);
  ctx.syncDesktopHeaderClearance();
  inner.clientWidth = 1120;
  ctx.syncDesktopHeaderClearance();
  assert.deepEqual(toggles, [["fw-stack-nav",true], ["fw-stack-nav",false]]);
});

test("unsupported usage levers are unavailable and send no mutations", t => {
  const w = dom(t, '<div id="usageEffLeversList">' + '<button data-usage-lever="opt"></button>'.repeat(6) +
    '</div><span id="usageEffActiveTag"></span>');
  w.eval(section("(function initUsageEffLevers()", "// Place the disclosure"));
  assert.equal(w.document.querySelectorAll("button:disabled").length, 6);
  assert.equal(w.usageEffActiveTag.textContent, "Unavailable");
});
