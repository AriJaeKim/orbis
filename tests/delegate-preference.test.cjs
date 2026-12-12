const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
const key = "prefer_local_colab_mesh_delegates";
const response = enabled => ({ ok: true, json: async () => ({ toggles: { [key]: enabled } }) });

test("Fleet preference hydrates, saves immediately and rolls back a rejected change", async () => {
  const card = html.slice(html.indexOf('id="fleetDelegateTitle"'), html.indexOf('aria-label="Fleet sections"'));
  assert.match(card, /id="fleetDelegatePreference"[^>]*role="switch"[^>]*aria-checked="false"/);
  assert.match(card, /Prefer Local LLM, Colab &amp; Other Computers/);
  assert.match(html, /#fleetDelegatePreference\s*\{[^}]*min-height: 44px/);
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
    $: id => id === "fleetDelegatePreference" && button,
    window: {}, maxUsageLive: () => true, maxUsageRevision: 0,
    showToast: msg => errors.push(msg),
    fetch(url, options) { calls.push([url, options]); return reply; }
  };
  vm.runInNewContext(html.slice(html.indexOf("  const delegatePreference ="),
    html.indexOf("  function loadMaximizeUsage()")), ctx);
  reply = response(true);
  await ctx.hydrateLiveMaximizeUsage();
  assert.equal(calls[0][0], "/v1/toggles");
  assert.equal(button.checked, "true");
  ctx.hydrateDelegatePreference({ [key]: false });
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
