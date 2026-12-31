const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");

const html = require("./support/web_page.cjs").dashboardPage();
for (const [id, key] of [["fleetDelegatePreference", "prefer_local_colab_mesh_delegates"], ["ossReuseCheck", "oss_reuse_check"]]) {
const response = enabled => ({ ok: true, json: async () => ({ toggles: { [key]: enabled } }) });

test(key + " hydrates, saves immediately and rolls back a rejected change", async () => {
  const card = html.slice(html.indexOf('id="fleetDelegateTitle"'), html.indexOf('aria-label="Fleet sections"'));
  assert.match(card, /id="fleetDelegatePreference"[^>]*role="switch"[^>]*aria-checked="false"/);
  assert.match(card, /Prefer Local LLM, Colab &amp; Other Computers/);
  assert.match(html, /#fleetDelegatePreference\s*\{[^}]*min-height: 44px/);
  assert.match(html, /id="settingsPageGeneral"[^]*?Check OSS projects before building \(permissive licenses only\)[^]*?id="ossReuseCheck" role="switch" aria-checked="true"/);
  const calls = [], errors = [];
  let click, reply;
  const button = {
    checked: "false",
    addEventListener(type, fn) { assert.equal(type, "click"); click = fn; },
    getAttribute() { return this.checked; },
    setAttribute(name, value) { assert.equal(name, "aria-checked"); this.checked = value; },
    querySelector() { return { setAttribute() {} }; }
  };
  const ctx = {
    $: name => name === id ? button : { addEventListener() {} },
    window: {}, liveRenderFp: {}, maxUsageLive: () => true, maxUsageRevision: 0, maxUsagePhase: "loading",
    renderMaximizeUsage() {}, renderOverviewStatus() {}, usageRecord: () => null, showUsage() {},
    showToast: msg => errors.push(msg),
    fetch(url, options) { calls.push([url, options]); return reply; }
  };
  vm.runInNewContext(html.slice(html.indexOf("  const delegatePreference ="),
    html.indexOf("  function loadMaximizeUsage()")), ctx);
  reply = response(true);
  await ctx.hydrateLiveMaximizeUsage();
  assert.equal(calls[0][0], "/v1/toggles");
  assert.equal(button.checked, "true");
  reply = response(false);
  await ctx.hydrateLiveMaximizeUsage();
  assert.equal(button.checked, "false");
  let resolve;
  reply = new Promise(done => { resolve = done; });
  const stale = ctx.hydrateLiveMaximizeUsage();
  reply = response(true);
  const save = click();
  assert.equal(button.checked, "true");
  assert.equal(button.disabled, true);
  await save;
  resolve(response(false));
  await stale;
  const [url, options] = calls.at(-1);
  assert.equal(url, "/v1/toggles");
  assert.equal(options.method, "PATCH");
  assert.deepEqual(JSON.parse(options.body), { [key]: true });
  assert.equal(button.checked, "true");
  assert.equal(errors.length, 0);
  reply = { ok: false };
  await click();
  assert.equal(button.checked, "true");
  assert.equal(button.disabled, false);
  assert.match(errors[0], /Could not save/);
});
}
