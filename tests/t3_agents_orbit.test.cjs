const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");

function element() {
  return {
    style: {}, children: [], textContent: "", setAttribute() {}, querySelector() { return null; },
    replaceChildren() { this.children = []; }, append(...n) { this.children.push(...n); },
    appendChild(n) { this.append(n); }, addEventListener() {}
  };
}

function slice(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i + start.length);
  assert.ok(i >= 0 && j > i, "missing section: " + start);
  return html.slice(i, j);
}

function setup(saved = null) {
  const window = { __fwAllDelegates: [], __fwAllAdhocThreads: [], liveData: null, __fwOrchPromptActive: false };
  const ctx = vm.createContext({
    window, document: { getElementById: element, createElement: element },
    localStorage: { getItem: key => key === "fw.t3Running.v1" ? saved : null },
    activeFilter: "", isRunningStatus: s => s === "running", refreshCalls: 0, orbitCalls: [],
    updateFloatingPill() {}
  });
  window.__fwRefreshOrchPipeline = () => { ctx.refreshCalls++; };
  window.__fwOrbit = { setT3Agents: info => ctx.orbitCalls.push(info) };
  vm.runInContext(slice("let t3Snapshot = [];", "let t3Pending;"), ctx);
  vm.runInContext(slice("function isLiveRunningState(", "function parseGateQueueCounts("), ctx);
  vm.runInContext(slice("function parseGateQueueCounts(", "function buildStageStates("), ctx);
  vm.runInContext(slice("function buildStageStates(", "function syncFloatingAgentPill("), ctx);
  return ctx;
}
const publish = (ctx, snapshot, connected = true) => {
  ctx.snap = snapshot; ctx.conn = connected;
  vm.runInContext("t3Snapshot = snap; t3Connected = conn; t3PublishAgents();", ctx);
};
const pill = ctx => vm.runInContext("buildStageStates().floatAgentsText", ctx);
const agents = ctx => vm.runInContext("collectUnifiedLiveAgents(null, null, false)", ctx);

test("running T3 threads move the Agents pill off idle and back when they finish or disconnect", () => {
  const ctx = setup();
  assert.equal(pill(ctx), "Agents idle");
  publish(ctx, [{ id: "a", openRun: true, title: "A" }, { id: "b", status: "running" }, { id: "c", status: "idle" }]);
  assert.equal(pill(ctx), "Agents 2 running");
  assert.equal(agents(ctx).activeCount, 2);
  publish(ctx, [{ id: "a", openRun: true, title: "A" }]);
  assert.equal(pill(ctx), "Agents 1 running");
  publish(ctx, [{ id: "a", status: "idle" }]);
  assert.equal(pill(ctx), "Agents idle");
  publish(ctx, [{ id: "a", openRun: true }], false);
  assert.equal(ctx.window.__fwT3Agents.running, 0);
  assert.equal(pill(ctx), "Agents idle");
});

test("T3 publish dedupes ids, honors the Running toggle and refreshes pill and Orbit once per change", () => {
  const ctx = setup();
  publish(ctx, [{ id: "a", openRun: true }, { id: "a", openRun: true }, { id: "b", openRun: true }]);
  assert.equal(ctx.window.__fwT3Agents.running, 2);
  assert.equal(ctx.refreshCalls, 1);
  assert.equal(ctx.orbitCalls.length, 1);
  assert.equal(ctx.orbitCalls[0].running, 2);
  publish(ctx, [{ id: "a", openRun: true }, { id: "b", openRun: true }]);
  assert.equal(ctx.refreshCalls, 1, "unchanged poll does not re-render");
  publish(ctx, []);
  assert.equal(ctx.refreshCalls, 2);
  assert.equal(ctx.orbitCalls[1].running, 0);
  const off = setup("0");
  publish(off, [{ id: "a", openRun: true }]);
  assert.equal(off.window.__fwT3Agents.running, 0);
  assert.equal(off.window.__fwT3Agents.connected, false);
  assert.equal(pill(off), "Agents idle");
});

test("T3 threads are not double-counted with daemon delegates or live telemetry", () => {
  const ctx = setup();
  ctx.window.__fwAllDelegates = [{ thread_id: "SHARED", status: "running", title: "Delegate" },
    { thread_id: "d2", status: "running" }];
  publish(ctx, [{ id: "shared", openRun: true }, { id: "t3only", openRun: true }]);
  assert.equal(agents(ctx).activeCount, 3);
  assert.equal(pill(ctx), "Agents 3 running");
  const live = { active_agents: { count: 3, t3: { running_runs: 2, by_provider: { codex: 2 } } } };
  ctx.live = live;
  const sum = vm.runInContext("collectUnifiedLiveAgents(live, null, false)", ctx);
  assert.equal(sum.activeCount, 3, "numeric live totals never add on top of listed agents");
  assert.ok(!sum.activeNames.some(n => /^codex/i.test(n)), "provider placeholders yield to real T3 threads");
});

test("Orbit has a dedicated T3 node wired to the hub, live reading, firing and engine API", () => {
  assert.match(html, /\{ id: "t3", label: "T3 Agents", shell: "inner"/);
  assert.match(html, /\["fw-daemon", "t3", "provider"\]/);
  assert.match(html, /setN\("t3", t3AgentsReading\(\)\)/);
  assert.match(html, /if \(t3AgentsInfo\(\)\.running > 0\) firing\.t3 = true;/);
  assert.match(html, /updateLive: applyLiveToOrbit,\r?\n\s+setT3Agents,/);
  assert.match(html, /window\.__fwOrbit\.setT3Agents\(info\)/);
});

test("T3 node reading shows unknown, offline, idle and running states", () => {
  const window = {};
  const ctx = vm.createContext({ window });
  vm.runInContext(slice("function t3AgentsInfo()", "function setT3Agents()"), ctx);
  const read = () => vm.runInContext("t3AgentsReading()", ctx);
  assert.equal(read().isUnknown, true);
  window.__fwT3Agents = { connected: false, running: 4, threads: [] };
  let r = read();
  assert.deepEqual([r.isOff, r.tone, r.loadText], [true, "off", "OFF"]);
  window.__fwT3Agents = { connected: true, running: 0, threads: [] };
  r = read();
  assert.deepEqual([r.isOff, r.tone, r.status, r.loadText, r.latText], [false, "ok", "IDLE", "0 run", "IDLE"]);
  window.__fwT3Agents = { connected: true, running: 2, threads: [{ id: "a", title: "Build" }, { id: "b" }] };
  r = read();
  assert.deepEqual([r.tone, r.status, r.loadText, r.latText, r.colorKey], ["info", "RUNNING", "2 run", "LIVE", "info"]);
  assert.match(r.desc, /2 T3 agents running: Build, b/);
  assert.ok(r.label && r.desc && r.status, "inspector fields present");
});
