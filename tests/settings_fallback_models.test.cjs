const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
function section(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return html.slice(i, j);
}

function setup(storage = new Map()) {
  const document = {
    createElement(tag) {
      return {
        tag, children: [], value: "", listeners: {},
        append(child) { this.children.push(child); },
        replaceChildren(fragment) { this.children = fragment.children; this.value = "Auto"; },
        focus() { document.activeElement = this; },
        addEventListener(name, fn) { this.listeners[name] = fn; },
        fire(name) { this.listeners[name]({preventDefault() {}}); },
        setCustomValidity(msg) { this.error = msg; },
        reportValidity() { assert.ok(this.error); },
      };
    },
    createDocumentFragment() { return this.createElement("fragment"); },
  };
  const select = document.createElement("select");
  const input = document.createElement("input");
  const form = document.createElement("form");
  form.hidden = true;
  const elements = {settingsDefaultModel: select, settingsCustomModelForm: form, settingsCustomModelId: input};
  const state = {providers: [], customProviders: [], defaultModel: "Auto"};
  const window = {localStorage: {getItem: k => storage.get(k), setItem: (k,v) => storage.set(k,v)}};
  const ctx = vm.createContext({document, window, state, $: id => elements[id], showToast() {}, saveLivePrefs() {}});
  vm.runInContext([
    'const instanceIds = new Map(), apiProfiles = new Map(), CUSTOMIZE_STORAGE_KEY = "prefs";',
    section("  const BUILTIN_COMPOSER_PROVIDERS =", "  let discovered = {}") + "let discovered = {};",
    section("  const modelAliases =", '  window.__fwReloadModelCatalog ='),
    section("  function unavailableFallback(", "  function renderProvidersModelsSettings("),
    section("  function saveCustomization()", "  function applySavedProviderCustomization("),
    "loadCustomization(); wireFallbackModels();",
  ].join("\n"), ctx);
  function choose(id) {
    assert.ok(select.children.flatMap(c => c.tag === "option" ? [c] : c.children).some(o => o.value === id));
    select.value = id;
    select.fire("change");
  }
  const group = label => select.children.find(c => c.label === label)?.children || [];
  return {ctx, select, input, form, state, group, choose, document, window};
}

test("live catalog, registry, profiles, custom and local models share the fallback picker", () => {
  const {ctx, select, group, state, window} = setup();
  state.customProviders.push({name: "My provider", models: ["org/my-model"]});
  ctx.mergeModelCatalog({
    catalog: [{provider: "codex", id: "gpt-6.3-astra", label: "GPT-6.3 Astra"}],
    providers: [{provider: "gemini", available: true, models: ["gemini-4-carbon", "gemini-4-neon"]}],
  }, {providers: {claude: {enabled: true, models: ["claude-opus-5-5"]}}},
  {profiles: [{provider: "claude", model: "claude-haiku-5-5"}]},
  {providers: [{id: "private", display_name: "Private", ingested_models: ["org/a"]}]});
  assert.equal(select.children[0].textContent, "Auto (Best Available)");
  assert.ok(select.children.flatMap(c => c.children).length > 4);
  assert.equal(group("Codex")[0].textContent, "GPT-6.3 Astra");
  assert.equal(group("Claude")[1].textContent, "Claude Haiku 5.5");
  assert.equal(group("Antigravity / Gemini")[0].disabled, true);
  assert.ok(group("Local LLM").some(o => o.value === "bonsai-2.5-27b"));
  assert.ok(group("Colab").some(o => o.textContent.includes("Colab T4")));
  assert.equal(group("My provider")[0].value, "org/my-model");
  assert.equal(group("Private")[0].value, "org/a");
  window.__fwRefreshFallbackCatalog([{id: "private", display_name: "Private", default_model: "org/b"}]);
  assert.deepEqual(group("Private").map(o => o.value), ["org/b"]);
});

test("a disappearing selection survives refresh and reload, then rejoins its group", () => {
  const storage = new Map();
  const {ctx, select, choose, group, document, window} = setup(storage);
  choose("gpt-6.2-sol");
  select.focus();
  const before = select.children;
  ctx.mergeModelCatalog({catalog: [{provider: "codex", id: "next"}]});
  assert.equal(select.children, before);
  document.activeElement = null;
  select.fire("blur");
  assert.equal(group("Saved")[0].value, select.value);
  const restored = setup(storage);
  assert.equal(restored.select.value, "gpt-6.2-sol");
  window.liveData = {providers: {codex: {models: ["gpt-6.2-sol"]}}};
  ctx.renderFallbackModels();
  assert.equal(group("Saved").length, 0);
  assert.equal(select.value, "gpt-6.2-sol");
  choose("Auto");
  assert.equal(setup(storage).select.value, "Auto");
});

test("custom draft is preserved during refresh and only valid trimmed IDs persist", () => {
  const storage = new Map();
  const {ctx, choose, input, form, document, select} = setup(storage);
  choose("");
  for (const value of ["  ", "<script>", "a".repeat(257), "x\u0001y", "gemini-4-carbon"]) {
    input.value = value;
    input.fire("input");
    form.fire("submit");
    assert.ok(input.error);
    assert.equal(storage.size, 0);
  }
  input.value = "  org/model:v2  ";
  input.fire("input");
  ctx.mergeModelCatalog({});
  assert.equal(document.activeElement, input);
  assert.equal(select.value, "");
  form.fire("submit");
  assert.ok(form.hidden);
  const restored = setup(storage);
  assert.equal(restored.group("Saved")[0].value, "org/model:v2");
  assert.equal(restored.select.value, "org/model:v2");
});
