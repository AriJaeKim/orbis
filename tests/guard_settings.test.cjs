const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { test } = require("node:test");
const vm = require("node:vm");

const html = readFileSync(join(__dirname, "../web/index.html"), "utf8");
const start = html.indexOf("  const SAFETY_TO_HOOK_KEY =");
const end = html.indexOf("  function renderSafety()", start);
assert.ok(start > 0 && end > start);

function mount() {
  const button = {
    getAttribute: () => "protectFiles",
    setAttribute(name, value) { this[name] = value; }
  };
  const nodes = {};
  const ctx = {
    document: { querySelectorAll: () => [button] },
    $: id => nodes[id] ??= {},
    escapeHtml: String,
    liveData: {},
    liveFetchErr: null,
    liveUsingCachedSnapshot: false
  };
  vm.runInNewContext(html.slice(start, end), ctx);
  return { ctx, nodes, button };
}

const snapshot = {
  available: true, enabled: false, active_count: 5,
  modules: [
    { key: "guard_paths", enabled: true, label: "Path guard" },
    { key: "guard_commands", enabled: false, label: "Command guard" },
    { key: "lesson_prompt_inject", enabled: true, label: "Lesson" }
  ]
};

test("only editable guards count as selections, independent of global enablement", () => {
  const { ctx, nodes, button } = mount();
  for (const enabled of [false, true, null]) {
    ctx.liveData.hooks = { ...snapshot, enabled };
    ctx.renderGuardSettings();
    const global = enabled === null ? "unknown" : enabled ? "on" : "off";
    const summary = "1/2 guards selected · global " + global;
    assert.equal(nodes.safetyRulesCountTag.textContent, summary);
    assert.equal(nodes.fwSafetyHooksMirrorPill.textContent, summary);
    assert.equal(button.disabled, false);
    assert.equal(button["aria-checked"], "true");
    assert.match(nodes.safetyGranularHooksList.innerHTML, /guard_paths/);
    assert.doesNotMatch(nodes.safetyGranularHooksList.innerHTML, /Lesson/);
  }
});

test("missing, stale and unavailable snapshots clear previous switch state", () => {
  const { ctx, nodes, button } = mount();
  for (const change of [
    { liveData: {} },
    { liveData: { hooks: { ...snapshot, available: false } } },
    { liveUsingCachedSnapshot: true },
    { liveFetchErr: "offline" }
  ]) {
    Object.assign(ctx, {
      liveData: { hooks: snapshot }, liveUsingCachedSnapshot: false, liveFetchErr: null
    });
    ctx.renderGuardSettings();
    assert.equal(button.disabled, false);
    Object.assign(ctx, change);
    ctx.renderGuardSettings();
    assert.equal(button.disabled, true);
    assert.equal(button["aria-checked"], "false");
    assert.equal(nodes.safetyGranularHooksList.innerHTML, "");
    assert.equal(nodes.safetyRulesCountTag.textContent, "Guard config unknown");
  }
});
