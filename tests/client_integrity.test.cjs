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
