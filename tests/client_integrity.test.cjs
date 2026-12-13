const test = require("node:test");
const assert = require("node:assert/strict");
const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8").replaceAll("\r", "");
function snippet(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i);
  return html.slice(i, j);
}

test("missing readings hold escalation without a production fault switch", () => {
  assert.doesNotMatch(html, /manualUnknownSim|maxuTelemetryToggle|simulateReply|\/api\/delegates/);
  const project = new Function("state", "liveData", "MAX_USAGE_LEVERS", "fmtPctOrUnknown",
    snippet("function cloudQuota(id)", "return [codexEntry") +
    "return [codexEntry, claudeEntry, geminiEntry, bonsaiEntry]; }\n" +
    snippet("function computeMaxUsageProjection()", "function setMaxUsageEnabled") +
    "return computeMaxUsageProjection();");
  const state = { providers: [], maximizeUsage: { enabled: true, modules: {} } };
  for (const data of [null, {}, {providers: {codex: {weekly_pct: null}}}]) {
    assert.equal(project(state, data, [], String).allUnknown, true);
  }
  state.providers.push({id: "codex", win7d: 0});
  assert.equal(project(state, {}, [], String).partialUnknown, true);
});

test("incomplete provider totals suppress shares, measured zero survives", () => {
  const read = new Function("W3", snippet("const numOrNull = (v) => (typeof v", "function telemetry()") +
    snippet("function telemetry() {\n    const d = snapshot();", "\n  }") + "\n  } return telemetry().providerMix;");
  const rows = { a: {processed_tokens: 1}, b: {} };
  const host = () => ({ metrics: () => ({}), data: () => ({token_economics: {by_range: {"24h": {by_provider: rows}}}}) });
  assert.equal(read(host), null);
  rows.b.processed_tokens = 0;
  assert.equal(read(host)[1].share, 0);
});

test("RAM and commit distinguish missing from measured zero", () => {
  const summary = new Function("hw", "const parts = [];" +
    snippet("const percent = value => Number.isFinite(value)", "if (provs.level)") + "return parts[0];");
  assert.equal(summary({}), "RAM Unknown (commit Unknown)");
  assert.equal(summary({ram: {used_pct: 0, commit_pct: 0}}), "RAM 0% (commit 0%)");
});

test("delegate failures stay distinct from a verified empty response", () => {
  const read = new Function("delRes", "delData", "window", "const allSubs=[], running=[], recentFinished=[], threads=[], nowMs=0, data=null;" +
    snippet("const delegates = delData?.delegates", "const adhocList =") +
    snippet("window.__fwOrchSubagents = {\n        loaded: delList", "try {") +
    "return window.__fwOrchSubagents;");
  const failed = read({ok: false, status: 503}, null, {});
  assert.match(failed.error, /503/);
  assert.equal(failed.totalSubagents, null);
  assert.equal(read({ok: true}, {delegates: []}, {}).totalSubagents, 0);
});

test("RAM footer and KPI preserve only measured percentages", () => {
  const render = new Function("hw", "$",
    snippet("// Bottom bar reflects real Disk", "// 3. Backlog panel") +
    snippet('$("kpiRamSub").textContent = (hw.ram', "\n    }"));
  const nodes = {};
  const ram = {used_gb: 4, total_gb: 8};
  render({ram: {commit_pct: 0}}, id => nodes[id] ??= {style: {}});
  assert.equal(nodes.kpiRamSub.textContent, "— · Commit 0%");
  for (const value of [undefined, null, NaN, Infinity, "0", 0]) {
    ram.used_pct = ram.commit_pct = value;
    render({ram}, id => nodes[id] ??= {style: {}});
    const pct = value === 0 ? "0%" : "—";
    assert.equal(nodes.ragTokenSummary.textContent, "RAM 4/8 GB (" + pct + ")");
    ram.used_pct = 0;
    render({ram}, id => nodes[id]);
    assert.equal(nodes.kpiRamSub.textContent, "0% · Commit " + pct);
  }
});

test("pipeline and floating pill distinguish delegate failure from idle", () => {
  const render = new Function("subSnap", "runningAgents",
    "const totalAgents = runningAgents, wtCount = null, agentSummary = {};" +
    snippet("const agentsUnavailable =", "// 4. CORE") +
    snippet("const recentDone = (subSnap", "return {") +
    "return [agentsVal, floatAgentsText];");
  const failed = {error: "503"};
  assert.deepEqual(render(failed, 0), ["?", "Agents unavailable"]);
  assert.deepEqual(render({}, 0), ["0 active", "Agents idle"]);
  assert.deepEqual(render(failed, 1), ["1 active", "Agents 1 running"]);
});

test("live machine percentages preserve measured zero and mark missing readings", () => {
  const build = new Function(snippet("function buildLiveMachines(data)", "function renderTeamGatePoolsMarkup") +
    "return buildLiveMachines;")();
  for (const value of [undefined, null, NaN, Infinity, "0", 0]) {
    const ram = {used_gb: 4, total_gb: 8, used_pct: value, commit_pct: value};
    const [card] = build({fleet: {nodes: [{is_self: true}]},
      hardware: {ram, cpu_pct: value, disk_c: {...ram, free_gb: 4}}});
    const pct = value === 0 ? "0%" : "—";
    assert.equal(card.sys.ram, `4 / 8 GB (${pct}) · Commit ${pct}`);
    assert.equal(card.sys.disk, `4 GB free · 4 / 8 GB (${pct})`);
    assert.equal(card.sys.cpu, pct);
    assert.equal(card.load, `RAM ${pct} · CPU ${pct}`);
  }
});
