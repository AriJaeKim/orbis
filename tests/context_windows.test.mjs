import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";

const html = readFileSync(new URL("../web/index.html", import.meta.url), "utf8");
const source = html.slice(html.indexOf("  function windowUpdate("), html.indexOf("  function bindPersonalRagSettings("));
const update = runInNewContext(source + "windowUpdate");
const compact = "auto_compact_threshold_tokens", clear = "auto_clear_threshold_tokens";
const global = { [compact]: 4000, [clear]: 8000 };
const rule = { task: "quick", model: "local", effort: "low", [clear]: 6000 };

test("profile edits preserve unrelated settings and allow deletion", () => {
  const policy = update({ compact_rearm_pct: 50 }, {auto_select_window:true}, [global, rule]);
  assert.equal(policy.threshold_overrides[0], rule);
  const edited = update(policy, {}, [global, {...rule, [clear]:7000}]);
  assert.equal(edited.threshold_overrides[0][clear], 7000);
  const removed = update(edited, {auto_select_window:false}, [{}]);
  assert.equal(removed.threshold_overrides.length, 0);
  assert.equal(removed.auto_select_window, false);
  assert.equal(removed.compact_rearm_pct, 50);
  assert.equal(removed[compact], undefined);
});

test("rejects duplicate or empty selectors and inherited equality", () => {
  for (const rows of [[global, rule, rule], [global, { [clear]:9000 }],
    [global, {task:"quick"}], [global, {...rule, [clear]:4000}], [{...global, [compact]:8001}]]) {
    assert.throws(() => update({}, {}, rows));
  }
});

test("settings load daemon bounds, add a preset, edit, save and remove it", async () => {
  class Element {
    constructor(tag) { this.tag = tag; this.children = []; this.dataset = {}; }
    append(child) { child.parent = this; this.children.push(child); }
    add(child) { this.append(child); }
    remove() { this.parent.children = this.parent.children.filter(x => x !== this); }
    replaceChildren(...items) { this.children = []; items.forEach(x => this.append(x)); }
    get childElementCount() { return this.children.length; }
    set value(v) { this.text = String(v); }
    get value() { return this.text ?? ""; }
    get valueAsNumber() { return Number(this.value); }
    querySelectorAll(selector) {
      return this.children.flatMap(x => [
        ...(selector === "[data-window-row]" ? x.dataset.windowRow !== undefined :
          selector.split(",").includes(x.tag) ? true : false) ? [x] : [],
        ...x.querySelectorAll(selector)
      ]);
    }
  }
  const nodes = Object.fromEntries(["form","fieldset","output","select","[data-add]","[data-reload]",
    "[data-profiles]","[data-global]"].map(key => [key, new Element(key)]));
  const flags = [...html.slice(html.indexOf("fwWindows"), html.indexOf("fwPersonalRag"))
    .matchAll(/type="checkbox" name="(.*?)"/g)].map(m => ({name:m[1]}));
  const fields = nodes.fieldset;
  fields.append(nodes["[data-global]"]);
  fields.append(nodes["[data-profiles]"]);
  const query = fields.querySelectorAll.bind(fields);
  fields.querySelectorAll = key => key.includes("checkbox") ? flags : query(key);
  const panel = { querySelector:key => nodes[key], addEventListener() {} };
  const data = {context_policy:global, min_tokens:4000, max_tokens:2000000, max_profiles:1,
    presets:[{task:"quick", ...global}]};
  const writes = [];
  runInNewContext(source + "bindContextWindows()", {
    document:{getElementById:() => panel, createElement:tag => new Element(tag)}, Option:Element,
    apiJsonLive:async () => ({ok:true,data}),
    putSettings:async (path, policy) => {
      writes.push({path,policy});
      return {ok:true,data:{...data,context_policy:policy}};
    }
  });
  await nodes["[data-reload]"].onclick();
  nodes.select.value = "0";
  nodes["[data-add]"].onclick();
  assert.equal(nodes["[data-add]"].disabled, true);
  const profiles = nodes["[data-profiles]"];
  const limit = profiles.querySelectorAll("input").find(x => x.name === clear);
  assert.equal(limit.min, data.min_tokens);
  assert.equal(limit.max, data.max_tokens);
  limit.value = 9000;
  const save = () => nodes.form.onsubmit({preventDefault(){}});
  await save();
  assert.equal(writes[0].path, "/v1/context-policy");
  assert.equal(writes[0].policy.threshold_overrides[0][clear], 9000);
  assert.equal(writes[0].policy.auto_select_window, true);
  profiles.querySelectorAll("button")[0].onclick();
  await save();
  assert.equal(writes[1].policy.threshold_overrides.length, 0);
});

test("auto-generates compact and clear tokens when task or effort changes and saves profile", async () => {
  class Element {
    constructor(tag) { this.tag = tag; this.children = []; this.dataset = {}; }
    append(child) { child.parent = this; this.children.push(child); }
    add(child) { this.append(child); }
    remove() { this.parent.children = this.parent.children.filter(x => x !== this); }
    replaceChildren(...items) { this.children = []; items.forEach(x => this.append(x)); }
    get childElementCount() { return this.children.length; }
    set value(v) { this.text = String(v); }
    get value() { return this.text ?? ""; }
    get valueAsNumber() { return Number(this.value); }
    querySelectorAll(selector) {
      return this.children.flatMap(x => [
        ...(selector === "[data-window-row]" ? x.dataset.windowRow !== undefined :
          selector.split(",").includes(x.tag) ? true : false) ? [x] : [],
        ...x.querySelectorAll(selector)
      ]);
    }
  }
  const nodes = Object.fromEntries(["form","fieldset","output","select","[data-add]","[data-reload]",
    "[data-profiles]","[data-global]"].map(key => [key, new Element(key)]));
  const flags = [...html.slice(html.indexOf("fwWindows"), html.indexOf("fwPersonalRag"))
    .matchAll(/type="checkbox" name="(.*?)"/g)].map(m => ({name:m[1]}));
  const fields = nodes.fieldset;
  fields.append(nodes["[data-global]"]);
  fields.append(nodes["[data-profiles]"]);
  const query = fields.querySelectorAll.bind(fields);
  fields.querySelectorAll = key => key.includes("checkbox") ? flags : query(key);
  const panel = { querySelector:key => nodes[key], addEventListener() {} };
  const data = {
    context_policy: global, min_tokens: 4000, max_tokens: 2000000, max_profiles: 4,
    presets: [
      { task: "quick", [compact]: 40000, [clear]: 80000 },
      { task: "deep_audit", [compact]: 100000, [clear]: 160000 }
    ]
  };
  const writes = [];
  runInNewContext(source + "bindContextWindows()", {
    document:{getElementById:() => panel, createElement:tag => new Element(tag)}, Option:Element,
    apiJsonLive:async () => ({ok:true,data}),
    putSettings:async (path, policy) => {
      writes.push({path,policy});
      return {ok:true,data:{...data,context_policy:policy}};
    }
  });
  await nodes["[data-reload]"].onclick();
  nodes.select.value = "";
  nodes["[data-add]"].onclick();
  const profiles = nodes["[data-profiles]"];
  const taskSel = profiles.querySelectorAll("select").find(x => x.name === "task");
  const effortSel = profiles.querySelectorAll("select").find(x => x.name === "effort");
  const compactInp = profiles.querySelectorAll("input").find(x => x.name === compact);
  const clearInp = profiles.querySelectorAll("input").find(x => x.name === clear);
  assert.equal(compactInp.value, "40000");
  assert.equal(clearInp.value, "80000");

  taskSel.value = "deep_audit";
  effortSel.value = "high";
  effortSel.onchange();
  assert.equal(compactInp.value, "125000");
  assert.equal(clearInp.value, "200000");

  await nodes.form.onsubmit({preventDefault(){}});
  assert.equal(writes.length, 1);
  assert.equal(writes[0].policy.threshold_overrides[0].task, "deep_audit");
  assert.equal(writes[0].policy.threshold_overrides[0].effort, "high");
  assert.equal(writes[0].policy.threshold_overrides[0][compact], 125000);
  assert.equal(writes[0].policy.threshold_overrides[0][clear], 200000);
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
  class Element {
    constructor(tag) { this.tag = tag; this.children = []; this.dataset = {}; }
    append(child) { child.parent = this; this.children.push(child); }
    add(child) { this.append(child); }
    replaceChildren(...items) { this.children = []; items.forEach(x => this.append(x)); }
    get childElementCount() { return this.children.length; }
    set value(v) { this.text = String(v); }
    get value() { return this.text ?? ""; }
    get valueAsNumber() { return this.value === "" ? NaN : Number(this.value); }
    querySelectorAll(selector) {
      return this.children.flatMap(x => [
        ...(selector.split(",").includes(x.tag) ? [x] : []), ...x.querySelectorAll(selector)]);
    }
  }
  const nodes = Object.fromEntries(["form", "fieldset", "output", "select", "[data-add]", "[data-reload]",
    "[data-profiles]", "[data-global]", "[data-tools]"].map(key => [key, new Element(key)]));
  nodes.fieldset.append(nodes["[data-global]"]);
  const flags = [{ name: "auto_select_window" }];
  nodes.fieldset.querySelectorAll = key => key.includes("checkbox") ? flags : Element.prototype.querySelectorAll.call(nodes.fieldset, key);
  const panel = { querySelector: key => nodes[key], addEventListener() {} };
  const data = { context_policy: {}, min_tokens: 4000, max_tokens: 2000000, max_profiles: 2,
    presets: [{ task: "quick", [compact]: 40000, [clear]: 80000 }] };
  runInNewContext(source + "bindContextWindows()", {
    document: { getElementById: () => panel, createElement: tag => new Element(tag) }, Option: Element,
    apiJsonLive: async () => ({ ok: true, data }), putSettings: async () => ({ ok: true, data })
  });
  assert.equal(nodes["[data-tools]"].hidden, undefined);
  await nodes["[data-reload]"].onclick();
  assert.equal(nodes["[data-tools]"].hidden, false);
  const inputs = nodes["[data-global]"].querySelectorAll("input");
  assert.deepEqual(inputs.map(x => x.placeholder), ["Recommended 40,000", "Recommended 80,000"]);
  assert.deepEqual(inputs.map(x => x.value), ["", ""]);
  nodes["[data-add]"].onclick();
  const profile = nodes["[data-profiles]"].querySelectorAll("input").filter(x => x.name !== "model");
  assert.deepEqual(profile.map(x => x.value), ["40000", "80000"]);
});
