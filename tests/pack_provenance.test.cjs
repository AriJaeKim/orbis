"use strict";
const {test} = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const {createRequire} = require("node:module");
const {JSDOM} = createRequire(require.resolve("../desktop/package.json"))("jsdom");

const finding = {asset: 0, rule_id: "instruction-override", severity: "high", line: 2,
  message: "<img src=x>", asset_sha256: "b".repeat(64), waivable: true, waived: false};
const pack = {id: "one", source: {repo: "https://github.com/example/packs", sha: "c".repeat(40), subdir: "a"}};

const asset = name => fs.readFileSync("web/assets/" + name, "utf8");

async function mount(t, respond = () => ({})) {
  const dom = new JSDOM('<div id="panel"></div><div id="status"></div><div id="root"></div>', {runScripts: "outside-only"});
  const win = dom.window, calls = [];
  t.after(() => win.close());
  win.prompt = () => " Quoted example ";
  win.fetch = async (path, options) => {
    calls.push([path, options.method, options.body && JSON.parse(options.body)]);
    assert.equal(options.headers.Authorization, "Bearer fixture");
    assert.equal(options.redirect, "error");
    const body = respond(path, options.method);
    return {ok: !body.error, status: body.error ? 503 : 200, json: async () => body};
  };
  win.routes = await import("data:text/javascript;base64," + Buffer.from(asset("generated/v1-routes.js")).toString("base64"));
  win.eval(asset("pack_provenance.js").replaceAll('import("./generated/v1-routes.js")', "Promise.resolve(window.routes)"));
  const byId = id => win.document.getElementById(id);
  const context = {panel: byId("panel"), status: byId("status"), reloads: 0,
    headers: () => ({Authorization: "Bearer fixture"}), reload() { this.reloads++; }};
  const click = async (node, label) => {
    [...node.querySelectorAll("button")].find(b => b.textContent === label).click();
    await new Promise(resolve => setTimeout(resolve, 5));
  };
  return {ui: win.FWPackProvenance, win, calls, context, click, root: byId("root")};
}

test("a pinned pack is labeled as not fetched and never as verified", async t => {
  const {ui, context} = await mount(t);
  const node = ui.details(context, pack, {state: "pinned", findings: [], waivers: []});
  assert.equal(node.querySelector("summary").textContent, "Pinned (not fetched)");
  assert.match(node.textContent, /never downloads it/);
  assert.doesNotMatch(node.textContent + JSON.stringify(ui.STATES), /verified/i);
  assert.equal(ui.details(context, {id: "music"}, undefined), null);
});

test("a finding can be waived and restored, and its text is not markup", async t => {
  const {ui, context, calls, click} = await mount(t);
  const {asset, rule_id, line, asset_sha256} = finding;
  const waiver = {asset, rule_id, line, asset_sha256, reason: "Quoted example"};
  let node = ui.details(context, pack, {state: "local", findings: [finding], waivers: []});
  assert.equal(node.querySelector("img"), null);
  assert.match(node.textContent, /1 to review/);
  await click(node, "Waive line");
  assert.deepEqual(calls[0], ["/v1/packs/one/waivers", "PUT", {waivers: [waiver]}]);
  node = ui.details(context, pack, {state: "pinned", findings: [{...finding, waived: true}], waivers: [waiver]});
  await click(node, "Remove waiver");
  assert.deepEqual(calls[1][2], {waivers: []});
  assert.equal(context.reloads, 2);
  node = ui.details(context, pack, {state: "local", findings: [{...finding, waivable: false}], waivers: []});
  assert.equal(node.querySelector("button"), null);
});

test("a finding in a pack label names the field and keeps other waivers", async t => {
  const {ui, context, calls, click} = await mount(t);
  const {asset, ...rest} = finding;
  const label = {...rest, field: "description"};
  const pick = ({rule_id, line, asset_sha256}) => ({rule_id, line, asset_sha256, reason: "Quoted example"});
  const other = {asset, ...pick(finding)}, own = {field: "description", ...pick(label)};
  let node = ui.details(context, pack, {state: "blocked", findings: [label], waivers: [other]});
  assert.match(node.querySelector("summary").textContent, /^Blocked by the scan/);
  assert.match(node.querySelector("li").textContent, /^Description · high/);
  await click(node, "Waive line");
  assert.deepEqual(calls[0][2], {waivers: [other, own]});
  node = ui.details(context, pack, {state: "pinned", findings: [{...label, waived: true}], waivers: [other, own]});
  await click(node, "Remove waiver");
  assert.deepEqual(calls[1][2], {waivers: [other]});
});

test("local removals can be undone and built-in ones cannot", async t => {
  const {ui, win, context, calls, click, root} = await mount(t, () => ({removals: [
    {id: "old", match: "id_only", reason: "Withdrawn", built_in: true},
    {id: "mine", match: "id_only", reason: "Unused", built_in: false}]}));
  await ui.renderRemovals(context, root);
  const [shipped, local] = root.querySelectorAll("li");
  assert.match(shipped.textContent, /Ships with Orbis/);
  assert.equal(shipped.querySelector("button"), null);
  await click(local, "Allow again");
  assert.deepEqual(calls.at(-1), ["/v1/pack-removals/mine", "DELETE", undefined]);
  root.querySelector("[name=id]").value = "bad";
  root.querySelector("[name=repo]").value = "https://github.com/example/packs";
  root.querySelector("[name=reason]").value = "Withdrawn";
  root.querySelector("form").dispatchEvent(new win.Event("submit", {cancelable: true}));
  assert.deepEqual(calls.at(-1), ["/v1/pack-removals", "POST",
    {id: "bad", match: "id_or_repo", reason: "Withdrawn", repo: "https://github.com/example/packs"}]);
});

test("an unreadable removal list is reported", async t => {
  const {ui, context, root} = await mount(t, () => ({error: {code: "pack_removals_unavailable"}}));
  await ui.renderRemovals(context, root);
  assert.match(root.textContent, /unavailable: pack_removals_unavailable/);
});
