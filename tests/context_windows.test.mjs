import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import { dashboardPage } from "./support/web_page.cjs";

const html = dashboardPage();
const source = html.slice(html.indexOf("  function windowUpdate("), html.indexOf("  function bindPersonalRagSettings("));
const update = runInNewContext(source + "windowUpdate");
const compact = "auto_compact_threshold_tokens", clear = "auto_clear_threshold_tokens";
const global = { [clear]: 120000, [compact]: 175000 };
const rule = { task: "quick", model: "local", effort: "low", [clear]: 100000 };

test("profile edits preserve unrelated settings and allow deletion", () => {
  const policy = update({ compact_rearm_pct: 50 }, {auto_select_window:true}, [global, rule]);
  assert.equal(policy.threshold_overrides[0], rule);
  const edited = update(policy, {}, [global, {...rule, [clear]:135000}]);
  assert.equal(edited.threshold_overrides[0][clear], 135000);
  const exactBoundary = update(policy, {}, [global, {...rule, [clear]:135000, [compact]:175000}]);
  assert.equal(exactBoundary.threshold_overrides[0][clear], 135000);
  const clearOnly = update({}, {}, [{}, { task: "quick", [clear]: 19000 }]);
  assert.equal(clearOnly.threshold_overrides[0][clear], 19000);
  assert.equal(clearOnly.threshold_overrides[0][compact], undefined);
  const removed = update(edited, {auto_select_window:false}, [{}]);
  assert.equal(removed.threshold_overrides.length, 0);
  assert.equal(removed.auto_select_window, false);
  assert.equal(removed.compact_rearm_pct, 50);
  assert.equal(removed[compact], undefined);
});

test("rejects duplicate or empty selectors and clear+40K headroom violations", () => {
  for (const rows of [
    [global, rule, rule],
    [global, { [clear]: 100000 }],
    [global, { task: "quick" }],
    // Inherited global compact 175K: clear 135_001 violates clear + 40_000 <= compact.
    [global, { ...rule, [clear]: 135001 }],
    // Equal or inverted clear/compact pairs are rejected.
    [global, { ...rule, [clear]: 175000 }],
    [{ [clear]: 150000, [compact]: 155000 }],
    [{ [clear]: 160000, [compact]: 120000 }],
    // Inherited global clear 120K: row compact 159_999 violates 40K headroom.
    [global, { task: "standard", [compact]: 159999 }],
  ]) {
    assert.throws(() => update({}, {}, rows));
  }
});

function createContextWindowsHarness(data, writes) {
  class Element {
    constructor(tag) { this.tag = tag; this.children = []; this.dataset = {}; }
    append(child) { child.parent = this; this.children.push(child); }
    add(child) { this.append(child); }
    remove() { this.parent.children = this.parent.children.filter(x => x !== this); }
    replaceChildren(...items) { this.children = []; items.forEach(x => this.append(x)); }
    get childElementCount() { return this.children.length; }
    set value(v) { this.text = String(v); }
    get value() { return this.text ?? ""; }
    get valueAsNumber() { return this.value === "" ? NaN : Number(this.value); }
    querySelectorAll(selector) {
      return this.children.flatMap(x => [
        ...(selector === "[data-window-row]" ? x.dataset.windowRow !== undefined :
          selector.split(",").includes(x.tag) ? true : false) ? [x] : [],
        ...x.querySelectorAll(selector)
      ]);
    }
  }
  const nodes = Object.fromEntries(["form","fieldset","output","select","[data-add]","[data-reload]",
    "[data-profiles]","[data-global]","[data-tools]"].map(key => [key, new Element(key)]));
  const flags = [...html.slice(html.indexOf("fwWindows"), html.indexOf("fwPersonalRag"))
    .matchAll(/type="checkbox" name="(.*?)"/g)].map(m => ({name:m[1]}));
  const fields = nodes.fieldset;
  fields.append(nodes["[data-global]"]);
  fields.append(nodes["[data-profiles]"]);
  const query = fields.querySelectorAll.bind(fields);
  fields.querySelectorAll = key => key.includes("checkbox") ? flags : query(key);
  const panel = { querySelector:key => nodes[key], addEventListener() {} };
  runInNewContext(source + "bindContextWindows()", {
    document:{getElementById:() => panel, createElement:tag => new Element(tag)}, Option:Element,
    apiJsonLive:async () => ({ok:true,data}),
    putSettings:async (path, policy) => {
      writes.push({path,policy});
      return {ok:true,data:{...data,context_policy:policy}};
    }
  });
  return nodes;
}

test("settings load daemon bounds, add a preset, edit, save and remove it", async () => {
  const data = {context_policy:global, min_tokens:4000, max_tokens:2000000, max_profiles:1,
    presets:[{task:"standard", [clear]: 14400, [compact]: 54400}]};
  const writes = [];
  const nodes = createContextWindowsHarness(data, writes);
  await nodes["[data-reload]"].onclick();
  nodes.select.value = "0";
  nodes["[data-add]"].onclick();
  assert.equal(nodes["[data-add]"].disabled, true);
  const profiles = nodes["[data-profiles]"];
  const limit = profiles.querySelectorAll("input").find(x => x.name === clear);
  assert.equal(limit.min, data.min_tokens);
  assert.equal(limit.max, data.max_tokens);
  limit.value = 14000;
  const save = () => nodes.form.onsubmit({preventDefault(){}});
  await save();
  assert.equal(writes[0].path, "/v1/context-policy");
  assert.equal(writes[0].policy.threshold_overrides[0][clear], 14000);
  assert.equal(writes[0].policy.threshold_overrides[0][compact], 54400);
  assert.equal(writes[0].policy.auto_select_window, true);
  profiles.querySelectorAll("button")[0].onclick();
  await save();
  assert.equal(writes[1].policy.threshold_overrides.length, 0);
});

test("Quick null-compact preset and task/effort auto-fill enforce clear+40K <= compact", async () => {
  const data = {
    context_policy: {}, min_tokens: 4000, max_tokens: 2000000, max_profiles: 4,
    presets: [
      { task: "quick", [compact]: null, [clear]: 19200 },
      { task: "standard", [compact]: 54400, [clear]: 14400 },
      { task: "deep_research", [compact]: 81600, [clear]: 41600 }
    ]
  };
  const writes = [];
  const nodes = createContextWindowsHarness(data, writes);
  await nodes["[data-reload]"].onclick();
  nodes.select.value = "";
  nodes["[data-add]"].onclick();
  const profiles = nodes["[data-profiles]"];
  const taskSel = profiles.querySelectorAll("select").find(x => x.name === "task");
  const effortSel = profiles.querySelectorAll("select").find(x => x.name === "effort");
  const compactInp = profiles.querySelectorAll("input").find(x => x.name === compact);
  const clearInp = profiles.querySelectorAll("input").find(x => x.name === clear);
  // Quick preset has auto_compact_threshold_tokens: null -> compact stays blank (never 4000).
  assert.equal(compactInp.value, "");
  assert.equal(clearInp.value, "19000");

  // Switching to deep_research + high scales both while preserving clear + 40_000 <= compact.
  taskSel.value = "deep_research";
  effortSel.value = "high";
  effortSel.onchange();
  assert.equal(compactInp.value, "102000");
  assert.equal(clearInp.value, "52000");
  assert.ok(Number(clearInp.value) + 40000 <= Number(compactInp.value));

  // Low effort on standard must still keep clear + 40_000 <= compact even when scaled gap < 40K.
  taskSel.value = "standard";
  effortSel.value = "low";
  effortSel.onchange();
  assert.equal(clearInp.value, "11000");
  assert.equal(compactInp.value, "51000");
  assert.ok(Number(clearInp.value) + 40000 <= Number(compactInp.value));

  // Switching back to quick clears the stale compact value cleanly and saves as clear-only.
  taskSel.value = "quick";
  effortSel.value = "medium";
  taskSel.onchange();
  assert.equal(compactInp.value, "");
  assert.equal(clearInp.value, "19000");

  await nodes.form.onsubmit({preventDefault(){}});
  assert.equal(writes.length, 1);
  assert.equal(writes[0].policy.threshold_overrides[0].task, "quick");
  assert.equal(writes[0].policy.threshold_overrides[0][compact], undefined);
  assert.equal(writes[0].policy.threshold_overrides[0][clear], 19000);
});

test("context windows card uses themed sections, grouped fields and a single action row", () => {
  const card = html.slice(html.indexOf('id="fwWindows"'), html.indexOf('id="fwPersonalRag"'));
  assert.doesNotMatch(card.replace(/<fieldset class="fw-cw-fields"/, ""), /<fieldset/);
  assert.match(card, /<fieldset class="fw-cw-fields" disabled hidden>/);
  assert.equal([...card.matchAll(/type="checkbox"/g)].length, 3);
  assert.equal([...card.matchAll(/class="fw-cw-flag"/g)].length, 3);
  const actions = card.slice(card.indexOf('class="fw-cw-actions"'), card.indexOf("<output"));
  for (const part of ['aria-label="Starting preset"', "data-add", 'type="submit"', "data-reload"]) {
    assert.ok(actions.includes(part), part + " belongs to the action row");
  }
  assert.match(html, /href="assets\/styles\/wave-abc-logo-a\.css"/);
  const waveCss = readFileSync(new URL("../web/assets/styles/wave-abc-logo-a.css", import.meta.url), "utf8");
  const css = waveCss.slice(waveCss.indexOf("/* Collapsible cards"), waveCss.indexOf(".fw-wave-status.is-ok"));
  assert.match(css, /\[data-window-row\] \{[^}]*border: 1px solid var\(--line\)[^}]*background: var\(--bg-raised\)/);
  assert.match(css, /\[data-window-row\] \{[^}]*grid-template-columns: repeat\(auto-fit/);
  assert.match(css, /\.fw-cw-flag input \{[^}]*accent-color: var\(--accent\)/);
  assert.match(css, /\.fw-cw-fields \{[^}]*border: 0/);
  assert.match(css, /#fleetDelegatePreference \{[^}]*padding-right: 44px/);
  assert.match(css, /#fwWindows > summary\.panel-head::after/);
});

test("blank token limits show honest placeholders and are never saved as values", async () => {
  const data = { context_policy: {}, min_tokens: 4000, max_tokens: 2000000, max_profiles: 2,
    presets: [{ task: "quick", [compact]: null, [clear]: 19200 }] };
  const writes = [];
  const nodes = createContextWindowsHarness(data, writes);
  assert.equal(nodes["[data-tools]"].hidden, undefined);
  await nodes["[data-reload]"].onclick();
  assert.equal(nodes["[data-tools]"].hidden, false);
  const inputs = nodes["[data-global]"].querySelectorAll("input");
  assert.deepEqual(inputs.map(x => x.placeholder), ["Not set", "Recommended 19,000"]);
  assert.deepEqual(inputs.map(x => x.value), ["", ""]);
  nodes["[data-add]"].onclick();
  const profile = nodes["[data-profiles]"].querySelectorAll("input").filter(x => x.name !== "model");
  assert.deepEqual(profile.map(x => x.value), ["", "19000"]);
});
