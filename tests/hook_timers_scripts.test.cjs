const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const html = readFileSync(join(__dirname, "../web/index.html"), "utf8");
const setup = html.slice(html.indexOf("  function setupAutomation()"), html.indexOf("  function setupHarnesses()"));

async function dashboard(bearer = "test") {
  const calls = [], controls = {}, fields = {};
  const make = () => ({
    children: [], append(child) { this.children.push(child); },
    replaceChildren() { this.children = []; }, reset() {}, focus() {}
  });
  const start = html.indexOf('id="automationPanel"');
  const markup = html.slice(start, html.indexOf("</section>", start));
  for (const [, id] of markup.matchAll(/id="([^"]+)"/g)) controls[id] = make();
  for (const [, name] of markup.matchAll(/name="([^"]+)"/g)) fields[name] = make();
  controls.automationEdit.elements = fields;
  const fold = { open: true, addEventListener(name, fn) { this[name] = fn; } };
  controls.automationPanel.closest = () => fold;
  controls.automationRefresh.click = () => controls.automationRefresh.onclick();
  controls.automationEdit.hidden = true;
  let approved = false;
  const script = {id:"hello", name:"Hello", path:"hello.py", updated_at_ms:12,
    permissions:{policy:"confirm", enabled:true, timeout_ms:500, allow_env_passthrough:["LANG"]}};
  const timer = {id:"clock", name:"Clock", status:"paused", cadence:{kind:"interval", interval_secs:60}};
  async function fetch(path, options) {
    assert.equal(options.credentials, "same-origin");
    if (!bearer) assert.equal(options.headers.Authorization, undefined);
    calls.push([path, options.method, options.body && JSON.parse(options.body)]);
    const data = path.endsWith("/logs") ? {logs:[{timed_out:true, error:"deadline"}]}
      : path.endsWith("/run") ? {result:{success:false, exit_code:7, stderr:"<failed>"}}
      : {scripts:[script], allowed_dirs:["scripts"], hook_timers:[timer]};
    return {ok:true, text:async () => JSON.stringify(data)};
  }
  new Function("$", "document", "fetch", "confirm", "harnessBearer", "harnessHeaders",
    setup + "\nsetupAutomation();")(id => controls[id], {createElement:make}, fetch, () => approved, bearer, () => ({Authorization: "Bearer " + bearer}));
  if (bearer) await controls.automationRefresh.onclick();
  else { fold.toggle(); await new Promise(resolve => setImmediate(resolve)); }
  function click(group, label) {
    const children = controls[group + "Rows"].children;
    return children.flatMap(child => [child, ...child.children]).find(b => b.textContent === label).onclick();
  }
  return {fields, calls, click, approve:() => approved = true,
    output:() => controls.automationOutput.textContent,
    save:() => controls.automationEdit.onsubmit({preventDefault(){}})};
}

test("opening the fold loads scripts and timers without a private bearer", async () => {
  const ui = await dashboard("");
  assert.deepEqual(ui.calls.map(call => call[0]), ["/v1/custom-scripts", "/v1/hook-timers"]);
  assert.equal(ui.output(), "");
});

test("confirmation gates each invocation and failed output stays text", async () => {
  const ui = await dashboard();
  await ui.click("script", "Run");
  assert.equal(ui.calls.length, 2);
  ui.approve();
  await ui.click("script", "Run");
  assert.deepEqual(ui.calls.at(-1), ["/v1/custom-scripts/hello/run", "POST", {confirmed_revision:12}]);
  assert.deepEqual(JSON.parse(ui.output()), {success:false, exit_code:7, stderr:"<failed>"});
});

test("editing validates argument types and preserves permissions", async () => {
  const ui = await dashboard();
  await ui.click("script", "Edit");
  ui.fields.args.value = "[42]";
  await ui.save();
  assert.match(ui.output(), /array of strings/);
  assert.equal(ui.calls.length, 2);
  ui.fields.args.value = '["two words"]';
  await ui.save();
  const [url, method, data] = ui.calls[2];
  assert.deepEqual([url, method], ["/v1/custom-scripts/hello", "PUT"]);
  assert.deepEqual(data.default_args, ["two words"]);
  assert.deepEqual(data.permissions.allow_env_passthrough, ["LANG"]);
});

test("create paused one-shot, inspect timeout logs and delete", async () => {
  const ui = await dashboard();
  await ui.click("timer", "+ Timer");
  ui.fields.title.value = "Once";
  ui.fields.path.value = "/usr/bin/true";
  ui.fields.kind.value = "once";
  ui.fields.schedule.value = "20";
  await ui.save();
  const [url, method, data] = ui.calls[2];
  assert.deepEqual([url, method, data.status], ["/v1/hook-timers", "POST", "paused"]);
  assert.deepEqual(data.cadence, {kind:"once", delay_secs:20});
  await ui.click("timer", "Logs");
  assert.equal(JSON.parse(ui.output()).logs[0].error, "deadline");
  ui.approve();
  await ui.click("timer", "Delete");
  assert.deepEqual(ui.calls.at(-2).slice(0,2), ["/v1/hook-timers/clock", "DELETE"]);
});
