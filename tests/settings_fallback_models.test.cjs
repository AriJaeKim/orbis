const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
function section(start, end, source = html) {
  const i = source.indexOf(start);
  const j = source.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return source.slice(i, j);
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
    section("  function formatEffortLabel(", "  const modelAliases ="),
    section("  const NL_ROUTE_TARGETS =", "  window.__fwHandleNlModelRoute ="),
    section("  const modelAliases =", '  window.__fwReloadModelCatalog ='),
    section("  let fallbackCatalog =", "  function renderProvidersModelsSettings("),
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

test("Carbon quick switch, schedule presets and stale discovery use the same model", () => {
  const {window, ctx} = setup();
  for (const alias of ["carbon", "Gemini 4 Carbon", "gemini-4-carbon"]) {
    const {target} = window.__fwParseNlModelRoute("switch to " + alias);
    assert.equal(target.model, "gemini-4-carbon");
    assert.equal(target.provider, "Antigravity");
  }
  ctx.mergeModelCatalog({providers: [{provider:"antigravity", available:true, models:[{id:"gemini-4-carbon"}]}]});
  for (const family of ["gemini", "auto"]) {
    assert.equal(window.fwScheduleModels(family).get("gemini-4-carbon"), "Gemini 4 Carbon");
  }
  assert.deepEqual([...window.fwScheduleModels("codex")].map(pair => [...pair]), [["", "Auto"]]);
  ctx.mergeModelCatalog({providers: [{provider: "antigravity", available: true,
    models: [
      {id: "gemini-4-carbon", supported_effort_levels: ["xhigh"]},
      {id: "google/gemini-4-carbon:latest", supported_effort_levels: ["xhigh"]},
      {id: "models/Gemini-4-Carbon", supported_effort_levels: ["xhigh"]},
      {id: "google/GEMINI-4-CARBON-XHIGH:latest", supported_effort_levels: ["xhigh"]},
      {id: "gemini-4-carbon-low", supported_effort_levels: ["xhigh"]},
    ]}]});
  for (const id of [
    "gemini-4-carbon",
    "google/gemini-4-carbon:latest",
    "models/Gemini-4-Carbon",
    "google/GEMINI-4-CARBON-XHIGH:latest",
    "gemini-4-carbon-low",
  ]) {
    assert.deepEqual([...window.fwModelEfforts("Gemini", id)], ["Auto", "Low", "Medium", "High"]);
    const row = window.FW_T3_MODEL_CATALOG.find(m => m.id === id);
    assert.deepEqual([...row.efforts], ["auto", "low", "medium", "high"]);
    assert.equal(row.default_effort, "high");
  }
});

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
  const carbon = group("Antigravity / Gemini").find(o => o.value === "gemini-4-carbon");
  assert.equal(carbon.textContent, "Gemini 4 Carbon");
  assert.ok(!carbon.disabled);
  const row = window.FW_T3_MODEL_CATALOG.find(m => m.id === carbon.value);
  assert.deepEqual([...row.efforts], ["auto", "low", "medium", "high"]);
  assert.equal(row.default_effort, "high");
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
  for (const value of ["  ", "<script>", "a".repeat(257), "x\u0001y"]) {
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

test("authoritative refresh removes unavailable and disappeared providers, models and effort choices", () => {
  const { ctx, window } = setup();
  ctx.mergeModelCatalog({providers: [
    { provider: "extra", available: true, models: ["old"] },
    { provider: "gone", available: true, models: ["stale"] },
    { provider: "codex", available: true, models: ["obsolete"] }
  ]});
  assert.ok(window.FW_MODEL_CATALOG.extra.includes("old"));
  ctx.mergeModelCatalog({catalog: [{provider:"extra",id:"old"}], providers: [
    { provider: "extra", available: false, models: ["old"] },
    { provider: "codex", available: false, models: ["obsolete"] }
  ]});
  assert.equal(window.FW_MODEL_CATALOG.extra, undefined);
  assert.equal(window.FW_MODEL_CATALOG.gone, undefined);
  assert.deepEqual([...window.FW_MODEL_CATALOG.Codex], ["Auto"]);
  assert.equal(vm.runInContext("instanceIds.size", ctx), 0);
  assert.equal(window.FW_T3_MODEL_CATALOG.some(m => ["old","obsolete","stale"].includes(m.id)), false);
  vm.runInContext(section("  function formatEffortLabel(", "  const modelAliases ="), ctx);
  assert.deepEqual([...window.fwPromptEfforts(["auto","high","max","persistent","ultrathink","ultra"])], ["auto","high","max"]);
  assert.ok(window.fwModelEfforts("Claude", "claude-opus-5-5").includes("Ultrathink"));
  assert.ok(!window.fwModelEfforts("Claude", "gone-model").includes("Ultrathink"));
  assert.deepEqual([...window.fwPromptEfforts(["auto", "ultrathink"], "gpt-6.3-astra")], ["auto"]);
});

test("Auto omits preview fields and preserves explicit and custom intent", () => {
  const route = {source:"auto", model:"preview", effort:"Low"};
  const auto = {provider:"Auto", model:"Auto", effort:"Auto", routed:route};
  const serialize = sel => vm.runInNewContext(section("      // Auto previews", "      // Claude-only permission mode: omitted")
    + "JSON.stringify(promptPayload)", {sel, promptPayload:{provider:"auto",model:"preview",resolved_model:"preview",effort:sel.effort === "Auto" ? route.effort : sel.effort}});
  assert.deepEqual(JSON.parse(serialize(auto)), {provider:"auto"});
  assert.deepEqual(JSON.parse(serialize({...auto, effort:"High"})), {provider:"auto", effort:"High"});
  assert.equal(JSON.parse(serialize({...auto, model:"preview"})).model, "preview");
  assert.equal(JSON.parse(serialize({...auto, routed:{...route,source:"custom"}})).effort, "Low");
  const routing = fs.readFileSync(path.join(__dirname, "../web/assets/ai_routing.js"), "utf8");
  const fields = vm.runInNewContext(section("  function requestFields(route)", "  async function run(taskId", routing) + "requestFields");
  assert.deepEqual({...fields(route)}, {provider:"auto"});
});

test("classifier feedback includes a zero confidence and the fallback reason", async () => {
  const messages = [];
  await vm.runInNewContext(section("    async function testAutoClassify()", "    const headerRow =") + "testAutoClassify()", {
    window:{prompt:() => "test"}, showToast:m => messages.push(m),
    fetch:async () => ({ok:true,json:async () => ({suggested_category:"docs",backend:"rules",confidence:0,fallback_reason:"low_confidence"})})
  });
  assert.match(messages[0], /docs .*rules.*confidence 0.*fallback: low_confidence/);
});

test("Helium and Astra keep provider defaults and supported effort choices", () => {
  const { window, ctx } = setup();
  for (const family of ["Gemini", "Antigravity"]) {
    assert.ok(window.FW_MODEL_CATALOG[family].includes("gemini-helium"));
    assert.deepEqual([...window.fwModelEfforts(family, "gemini-helium")], ["Auto","Low","Medium","High","XHigh"]);
  }
  for (const [provider, level] of [["Codex","medium"], ["Codex API Key","low"]]) {
    assert.ok(window.FW_MODEL_CATALOG[provider].includes("gpt-6.3-astra"));
    assert.equal(window.FW_T3_MODEL_CATALOG.find(m => m.provider === provider && m.id === "gpt-6.3-astra").default_effort, level);
    assert.ok(window.fwModelEfforts(provider, "gpt-6.3-astra").includes("Persistent"));
  }
  ctx.mergeModelCatalog({providers:[{provider:"codex",available:true,models:[
    {id:"gpt-6.3-astra",supported_effort_levels:["low","medium","persistent"]},
    {id:"future-model",supported_effort_levels:["medium"]}
  ]}]});
  assert.ok(window.fwModelEfforts("Codex", "gpt-6.3-astra").includes("Persistent"));
  assert.ok(window.FW_MODEL_CATALOG.Codex.includes("future-model"));
});

test("Claude 5.6 models keep medium default effort, ultrathink support and 5.5 compatibility", () => {
  const { window, ctx } = setup();
  for (const id of ["claude-opus-5-6", "claude-sonnet-5-6"]) {
    assert.ok(window.FW_MODEL_CATALOG.Claude.includes(id), id);
    const entry = window.FW_T3_MODEL_CATALOG.find(m => m.provider === "Claude" && m.id === id);
    assert.equal(entry.default_effort, "medium", id);
    assert.equal(entry.option_key, "effort", id);
    assert.equal(entry.ultracode, undefined, id);
    assert.deepEqual([...window.fwModelEfforts("Claude", id)], ["Auto", "Low", "Medium", "High", "XHigh", "Max", "Ultrathink"]);
  }
  for (const id of ["claude-opus-5-5", "claude-sonnet-5-5", "claude-fable-5-2", "claude-haiku-5-5"]) {
    assert.ok(window.FW_MODEL_CATALOG.Claude.includes(id), id);
    assert.ok(window.fwModelEfforts("Claude", id).includes("Ultrathink"), id);
  }
  ctx.mergeModelCatalog({providers:[{provider:"claudeAgent",available:true,models:[
    {id:"claude-opus-5-6",option_key:"effort",ultracode:[false,true],supported_effort_levels:["low","medium","high","xhigh","max","ultrathink"]},
    {id:"claude-sonnet-5-6",supported_effort_levels:["low","medium","high","xhigh","max","ultrathink"]}
  ]}]});
  for (const id of ["claude-opus-5-6", "claude-sonnet-5-6"]) {
    const merged = window.FW_T3_MODEL_CATALOG.find(m => m.provider === "Claude" && m.id === id);
    assert.equal(merged.default_effort, "medium", id);
    assert.equal(merged.option_key, "effort", id);
    assert.equal(merged.ultracode, undefined, id);
    assert.deepEqual([...window.fwModelEfforts("Claude", id)], ["Low", "Medium", "High", "XHigh", "Max", "Ultrathink"]);
  }

  // Explicit supports_reasoning_effort: false must not backfill fallback efforts, option_key, or ultracode.
  ctx.mergeModelCatalog({providers:[{provider:"claudeAgent",available:true,models:[
    {id:"claude-sonnet-5-6",label:"Claude Sonnet 5.6",supported_effort_levels:[],supports_reasoning_effort:false}
  ]}]});
  const disabled = window.FW_T3_MODEL_CATALOG.find(m => m.provider === "Claude" && m.id === "claude-sonnet-5-6");
  assert.equal(disabled.label, "Claude Sonnet 5.6");
  assert.deepEqual([...disabled.efforts], ["auto"]);
  assert.equal(disabled.default_effort, "auto");
  assert.equal(disabled.option_key, undefined);
  assert.equal(disabled.ultracode, undefined);
  assert.deepEqual([...window.fwModelEfforts("Claude", "claude-sonnet-5-6")], ["Auto"]);

  // Nested capabilities.supported_effort_levels and custom ingestion effort_levels must be normalized
  // before fallback defaults so restricted rows never receive fallback ultrathink/xhigh/max choices.
  ctx.mergeModelCatalog(
    {providers: [{provider: "claudeAgent", available: true, models: [
      {id: "claude-opus-5-6", capabilities: {supported_effort_levels: [" Low ", "medium", "high", "low"]}},
      {id: "claude-sonnet-5-6", supported_effort_levels: [], capabilities: {supported_effort_levels: ["low", "high"]}}
    ]}]},
    {},
    {},
    {providers: [{id: "custom-gw", display_name: "Custom GW", ingested_models: [
      {id: "claude-opus-5-6", effort_levels: ["Low", "High", "high"]}
    ]}]}
  );
  const nestedOpus = window.FW_T3_MODEL_CATALOG.find(m => m.provider === "Claude" && m.id === "claude-opus-5-6");
  assert.deepEqual([...nestedOpus.efforts], ["low", "medium", "high"]);
  assert.equal(nestedOpus.default_effort, "medium");
  assert.deepEqual([...window.fwModelEfforts("Claude", "claude-opus-5-6")], ["Low", "Medium", "High"]);
  const nestedSonnet = window.FW_T3_MODEL_CATALOG.find(m => m.provider === "Claude" && m.id === "claude-sonnet-5-6");
  assert.deepEqual([...nestedSonnet.efforts], ["low", "high"]);
  assert.equal(nestedSonnet.default_effort, "low");
  assert.deepEqual([...window.fwModelEfforts("Claude", "claude-sonnet-5-6")], ["Low", "High"]);
  const customGw = window.FW_T3_MODEL_CATALOG.find(m => m.provider === "Custom GW" && m.id === "claude-opus-5-6");
  assert.deepEqual([...customGw.efforts], ["low", "high"]);
  assert.deepEqual([...window.fwModelEfforts("Custom GW", "claude-opus-5-6")], ["Low", "High"]);
});

test("Carbon, Helium, and custom ingested models with supports_reasoning_effort: false suppress efforts and option_key", () => {
  const { window, ctx } = setup();
  ctx.mergeModelCatalog(
    {providers: [{provider: "antigravity", available: true, models: [
      {id: "gemini-4-carbon", label: "Gemini 4 Carbon", supports_reasoning_effort: false, supported_effort_levels: []},
      {id: "google/gemini-4-carbon:latest", capabilities: {supports_reasoning_effort: false}},
      {id: "gemini-helium", label: "Gemini Helium", supports_reasoning_effort: false, supported_effort_levels: []},
    ]}]},
    {},
    {},
    {providers: [{id: "custom-disabled", display_name: "Custom Disabled", ingested_models: [
      {id: "claude-sonnet-5-6", supports_reasoning_effort: false, effort_levels: []},
      {id: "gemini-4-carbon", supports_reasoning_effort: false, effort_levels: []},
    ]}]}
  );
  for (const [provider, id, expectedLabel] of [
    ["Antigravity", "gemini-4-carbon", "Gemini 4 Carbon"],
    ["Antigravity", "google/gemini-4-carbon:latest", "Gemini 4 Carbon"],
    ["Antigravity", "gemini-helium", "Gemini Helium"],
    ["Custom Disabled", "claude-sonnet-5-6", "claude-sonnet-5-6"],
    ["Custom Disabled", "gemini-4-carbon", "Gemini 4 Carbon"],
  ]) {
    const row = window.FW_T3_MODEL_CATALOG.find(m => m.provider === provider && m.id === id);
    assert.ok(row, `${provider}:${id}`);
    assert.equal(row.label, expectedLabel, `${provider}:${id}`);
    assert.deepEqual([...row.efforts], ["auto"], `${provider}:${id}`);
    assert.equal(row.default_effort, "auto", `${provider}:${id}`);
    assert.equal(row.option_key, undefined, `${provider}:${id}`);
    assert.equal(row.ultracode, undefined, `${provider}:${id}`);
    assert.deepEqual([...window.fwModelEfforts(provider, id)], ["Auto"], `${provider}:${id}`);
    if (provider === "Antigravity") {
      assert.deepEqual([...window.fwModelEfforts("Gemini", id)], ["Auto"], `Gemini:${id}`);
    }
  }
});

test("registry refresh callback preserves user_custom capabilities and does not restore efforts or Ultracode", () => {
  const { ctx, document, state, window } = setup();
  let onSnapshot = null;
  let cascadeCalls = 0;
  document.getElementById = id => ({ id });
  state.composer = { provider: "Claude", model: "Auto", effort: "Auto" };
  ctx.syncComposerModelCascade = () => { cascadeCalls += 1; };
  window.FWModelPanel = {
    mount(_el, cb) {
      onSnapshot = cb;
      return () => {};
    },
  };
  vm.runInContext(
    section("  window.__fwReloadModelCatalog =", "  function createDefaultEnabledProviders()"),
    ctx
  );
  assert.equal(typeof onSnapshot, "function");

  // Reproduce a user_custom Sonnet 5.6 entry with supports_reasoning_effort: false alongside
  // provider/catalog rows, plus a restricted Opus 5.6 override and disabled Carbon override.
  onSnapshot({
    data: {
      catalog: [
        { provider: "claudeAgent", id: "claude-sonnet-5-6", supported_effort_levels: ["low", "medium", "high", "ultrathink"] },
      ],
      providers: [
        {
          provider: "claudeAgent",
          available: true,
          models: [
            { id: "claude-sonnet-5-6", label: "Claude Sonnet 5.6", supported_effort_levels: [], supports_reasoning_effort: false },
            { id: "claude-opus-5-6", label: "Claude Opus 5.6", supported_effort_levels: ["low", "medium", "high", "xhigh", "max", "ultrathink"] },
          ],
        },
        {
          provider: "antigravity",
          available: true,
          models: [
            { id: "gemini-4-carbon", label: "Gemini 4 Carbon", supported_effort_levels: ["low", "medium", "high"] },
          ],
        },
      ],
    },
    providers: {
      providers: {
        claudeAgent: { enabled: true },
        antigravity: { enabled: true },
      },
    },
    capabilities: {},
    custom: {},
    registry: {
      models: [
        {
          source: "user_custom",
          provider_id: "claudeAgent",
          model_id: "claude-sonnet-5-6",
          label: "Claude Sonnet 5.6",
          capabilities: { supports_reasoning_effort: false },
        },
        {
          source: "user_custom",
          provider_id: "claudeAgent",
          model_id: "claude-opus-5-6",
          label: "Claude Opus 5.6",
          capabilities: { supports_reasoning_effort: true, supported_effort_levels: ["low", "high"] },
        },
        {
          source: "user_custom",
          provider_id: "antigravity",
          model_id: "gemini-4-carbon",
          label: "Gemini 4 Carbon",
          supports_reasoning_effort: false,
          capabilities: { supports_reasoning_effort: false },
        },
      ],
    },
  });

  assert.equal(cascadeCalls, 1);

  const sonnet = window.FW_T3_MODEL_CATALOG.find(m => m.provider === "Claude" && m.id === "claude-sonnet-5-6");
  assert.ok(sonnet);
  assert.equal(sonnet.label, "Claude Sonnet 5.6");
  assert.deepEqual([...sonnet.efforts], ["auto"]);
  assert.equal(sonnet.default_effort, "auto");
  assert.equal(sonnet.option_key, undefined);
  assert.equal(sonnet.ultracode, undefined);
  assert.deepEqual([...window.fwModelEfforts("Claude", "claude-sonnet-5-6")], ["Auto"]);

  const opus = window.FW_T3_MODEL_CATALOG.find(m => m.provider === "Claude" && m.id === "claude-opus-5-6");
  assert.ok(opus);
  assert.deepEqual([...opus.efforts], ["low", "high"]);
  assert.equal(opus.default_effort, "low");
  assert.deepEqual([...window.fwModelEfforts("Claude", "claude-opus-5-6")], ["Low", "High"]);

  const carbon = window.FW_T3_MODEL_CATALOG.find(m => m.provider === "Antigravity" && m.id === "gemini-4-carbon");
  assert.ok(carbon);
  assert.deepEqual([...carbon.efforts], ["auto"]);
  assert.equal(carbon.default_effort, "auto");
  assert.equal(carbon.option_key, undefined);
  assert.deepEqual([...window.fwModelEfforts("Antigravity", "gemini-4-carbon")], ["Auto"]);
  assert.deepEqual([...window.fwModelEfforts("Gemini", "gemini-4-carbon")], ["Auto"]);

  // Also honor pinned_by_user edits on auto_ingested models without resurrecting unavailable or disabled providers.
  onSnapshot({
    data: {
      providers: [
        {
          provider: "claudeAgent",
          available: true,
          models: [
            { id: "claude-opus-5-6", label: "Claude Opus 5.6", supported_effort_levels: ["low", "medium", "high", "ultrathink"] },
            { id: "claude-sonnet-5-6", label: "Claude Sonnet 5.6", supported_effort_levels: ["low", "medium", "high"] },
            { id: "claude-haiku-5-5", label: "Claude Haiku 5.5", supports_reasoning_effort: false, supported_effort_levels: [] },
          ],
        },
        {
          provider: "codex",
          available: true,
          models: [
            { id: "gpt-6.3-astra", label: "GPT-6.3 Astra", supported_effort_levels: ["low", "medium"] },
          ],
        },
        {
          provider: "antigravity",
          available: false,
          models: [{ id: "gemini-4-carbon", label: "Gemini 4 Carbon" }],
        },
      ],
    },
    providers: {
      providers: {
        claudeAgent: { enabled: true },
        codex: { enabled: true },
        antigravity: { enabled: true },
        disabled_prov: { enabled: false },
      },
    },
    capabilities: {},
    custom: {
      providers: [{ id: "disabled_custom", display_name: "Disabled Custom", enabled: false }],
    },
    registry: {
      models: [
        {
          source: "auto_ingested",
          provider_id: "claudeAgent",
          model_id: "claude-opus-5-6",
          efficiency_profile: { pinned_by_user: true },
          capabilities: { supports_reasoning_effort: true, supported_effort_levels: ["low", "high"] },
        },
        {
          source: "auto_ingested",
          provider_id: "claudeAgent",
          model_id: "claude-sonnet-5-6",
          efficiency_profile: { pinned_by_user: true },
          capabilities: { supports_reasoning_effort: false },
        },
        {
          source: "auto_ingested",
          provider_id: "claudeAgent",
          model_id: "claude-haiku-5-5",
          efficiency_profile: { pinned_by_user: true },
          capabilities: { supports_reasoning_effort: true },
        },
        {
          source: "auto_ingested",
          provider_id: "codex",
          model_id: "gpt-6.3-astra",
          efficiency_profile: { pinned_by_user: true },
          capabilities: { supports_tools: false },
        },
        {
          source: "auto_ingested",
          provider_id: "antigravity",
          model_id: "gemini-4-carbon",
          efficiency_profile: { pinned_by_user: true },
          capabilities: { supports_reasoning_effort: false },
        },
        {
          source: "auto_ingested",
          provider_id: "disabled_prov",
          model_id: "ghost-model",
          efficiency_profile: { pinned_by_user: true },
          capabilities: { supports_reasoning_effort: false },
        },
        {
          source: "user_custom",
          provider_id: "disabled_custom",
          model_id: "ghost-custom",
          capabilities: { supports_reasoning_effort: false },
        },
      ],
    },
  });

  const pinnedOpus = window.FW_T3_MODEL_CATALOG.find(m => m.provider === "Claude" && m.id === "claude-opus-5-6");
  assert.ok(pinnedOpus);
  assert.equal(pinnedOpus.label, "Claude Opus 5.6");
  assert.deepEqual([...pinnedOpus.efforts], ["low", "high"]);
  assert.equal(pinnedOpus.default_effort, "low");
  assert.equal(pinnedOpus.ultracode, undefined);
  assert.deepEqual([...window.fwModelEfforts("Claude", "claude-opus-5-6")], ["Low", "High"]);

  const pinnedSonnet = window.FW_T3_MODEL_CATALOG.find(m => m.provider === "Claude" && m.id === "claude-sonnet-5-6");
  assert.ok(pinnedSonnet);
  assert.deepEqual([...pinnedSonnet.efforts], ["auto"]);
  assert.equal(pinnedSonnet.default_effort, "auto");
  assert.equal(pinnedSonnet.option_key, undefined);
  assert.equal(pinnedSonnet.ultracode, undefined);

  const pinnedHaiku = window.FW_T3_MODEL_CATALOG.find(m => m.provider === "Claude" && m.id === "claude-haiku-5-5");
  assert.ok(pinnedHaiku);
  assert.ok(pinnedHaiku.efforts.includes("ultrathink"));

  const pinnedAstra = window.FW_T3_MODEL_CATALOG.find(m => m.provider === "Codex" && m.id === "gpt-6.3-astra");
  assert.ok(pinnedAstra);
  assert.deepEqual([...pinnedAstra.efforts], ["low", "medium"]);

  assert.equal(window.FW_T3_MODEL_CATALOG.some(m => m.id === "gemini-4-carbon"), false);
  assert.equal(window.FW_T3_MODEL_CATALOG.some(m => m.id === "ghost-model"), false);
  assert.equal(window.FW_T3_MODEL_CATALOG.some(m => m.id === "ghost-custom"), false);
});

test("disabled providers with stale available discovery rows and built-in fallbacks are excluded everywhere", () => {
  const { ctx, document, state, window } = setup();
  let onSnapshot = null;
  document.getElementById = id => ({ id });
  state.composer = { provider: "Codex", model: "Auto", effort: "Auto" };
  ctx.syncComposerModelCascade = () => {};
  window.FWModelPanel = {
    mount(_el, cb) {
      onSnapshot = cb;
      return () => {};
    },
  };
  vm.runInContext(
    section("  window.__fwReloadModelCatalog =", "  function createDefaultEnabledProviders()"),
    ctx
  );

  onSnapshot({
    data: {
      catalog: [
        { provider: "disabled_prov", id: "stale-cat-model", label: "Stale Cat" },
        { provider: "claudeAgent", id: "claude-opus-5-6", label: "Claude Opus 5.6" },
        { provider: "disabled_custom", id: "stale-custom-cat", label: "Stale Custom Cat" },
      ],
      providers: [
        {
          provider: "disabled_prov",
          available: true,
          models: [{ id: "stale-disc-model", label: "Stale Discovered" }],
        },
        {
          provider: "claudeAgent",
          available: true,
          models: [{ id: "claude-sonnet-5-6", label: "Claude Sonnet 5.6" }],
        },
        {
          provider: "disabled_custom",
          available: true,
          models: [{ id: "stale-custom-disc", label: "Stale Custom Discovered" }],
        },
        {
          provider: "codex",
          available: true,
          models: [{ id: "gpt-6.3-astra", label: "GPT-6.3 Astra", supported_effort_levels: ["low", "medium"] }],
        },
      ],
    },
    providers: {
      providers: {
        disabled_prov: { enabled: false, models: ["stale-reg-model"] },
        claude: { enabled: false },
        codex: { enabled: true },
      },
    },
    capabilities: {
      profiles: [
        { provider: "disabled_prov", model: "stale-cap-model" },
        { provider: "claudeAgent", model: "claude-haiku-5-5" },
      ],
    },
    custom: {
      providers: [
        { id: "disabled_custom", display_name: "Disabled Custom", enabled: false, ingested_models: ["stale-ingested"] },
      ],
    },
    registry: {
      models: [
        { source: "user_custom", provider_id: "disabled_prov", model_id: "ghost-reg" },
        { source: "user_custom", provider_id: "claudeAgent", model_id: "ghost-claude" },
      ],
    },
  });

  // None of the disabled providers' stale discovery, catalog, registry, custom, or DEFAULT_T3_MODEL_CATALOG models may survive.
  for (const id of [
    "stale-cat-model",
    "stale-disc-model",
    "stale-reg-model",
    "stale-cap-model",
    "ghost-reg",
    "stale-custom-cat",
    "stale-custom-disc",
    "stale-ingested",
    "claude-opus-5-6",
    "claude-sonnet-5-6",
    "claude-haiku-5-5",
    "ghost-claude",
  ]) {
    assert.equal(window.FW_T3_MODEL_CATALOG.some(m => m.id === id), false, `unexpected model survived: ${id}`);
  }
  assert.equal(
    window.FW_T3_MODEL_CATALOG.some(m => ["Claude", "disabled_prov", "disabled_custom", "Disabled Custom"].includes(m.provider)),
    false,
    "disabled provider rows must not survive into FW_T3_MODEL_CATALOG"
  );
  assert.equal(window.FW_MODEL_CATALOG.disabled_prov, undefined);
  assert.equal(window.FW_MODEL_CATALOG.disabled_custom, undefined);
  assert.deepEqual([...window.FW_MODEL_CATALOG.Claude], ["Auto"]);
  assert.ok(window.FW_T3_MODEL_CATALOG.some(m => m.provider === "Codex" && m.id === "gpt-6.3-astra"));
});

for (const [pinned, aliases] of [[false, false], [true, false], [false, true]])
  test((pinned ? "pinned" : aliases ? "alias user_custom" : "user_custom") + " registry rows without effort overrides preserve active upstream effort restrictions and disabled reasoning", () => {
  const { ctx, document, state, window } = setup();
  let onSnapshot = null;
  document.getElementById = id => ({ id });
  state.composer = { provider: "Claude", model: "Auto", effort: "Auto" };
  ctx.syncComposerModelCascade = () => {};
  window.FWModelPanel = {
    mount(_el, cb) {
      onSnapshot = cb;
      return () => {};
    },
  };
  vm.runInContext(
    section("  window.__fwReloadModelCatalog =", "  function createDefaultEnabledProviders()"),
    ctx
  );

  onSnapshot({
    data: {
      providers: [
        {
          provider: "claudeAgent",
          available: true,
          models: [
            {
              id: "claude-opus-5-6",
              label: "Claude Opus 5.6",
              supported_effort_levels: ["low", "high"],
            },
            {
              id: "claude-sonnet-5-6",
              label: "Claude Sonnet 5.6",
              supports_reasoning_effort: false,
              supported_effort_levels: [],
            },
          ],
        },
      ],
    },
    providers: {
      providers: {
        claudeAgent: { enabled: true },
      },
    },
    capabilities: {},
    custom: {},
    registry: {
      models: [
        {
          source: pinned ? "discovered" : "user_custom",
          efficiency_profile: { pinned_by_user: pinned },
          supported_effort_levels: ["low", "medium", "high", "xhigh", "max", "ultrathink"],
          default_effort: "medium", option_key: "effort",
          provider_id: aliases ? "claude" : "claudeAgent",
          model_id: "claude-opus-5-6",
          capabilities: { supports_tools: true },
        },
        {
          source: pinned ? "discovered" : "user_custom",
          efficiency_profile: { pinned_by_user: pinned },
          supported_effort_levels: ["low", "medium", "high", "xhigh", "max", "ultrathink"],
          default_effort: "medium", option_key: "effort",
          provider_id: aliases ? "anthropic" : "claudeAgent",
          model_id: "claude-sonnet-5-6",
          capabilities: { supports_tools: true },
        },
      ],
    },
  });

  const opus = window.FW_T3_MODEL_CATALOG.find(m => m.provider === "Claude" && m.id === "claude-opus-5-6");
  assert.ok(opus);
  assert.deepEqual([...opus.efforts], ["low", "high"]);
  assert.equal(opus.default_effort, "low");
  assert.deepEqual([...window.fwModelEfforts("Claude", "claude-opus-5-6")], ["Low", "High"]);

  const sonnet = window.FW_T3_MODEL_CATALOG.find(m => m.provider === "Claude" && m.id === "claude-sonnet-5-6");
  assert.ok(sonnet);
  assert.deepEqual([...sonnet.efforts], ["auto"]);
  assert.equal(sonnet.default_effort, "auto");
  assert.equal(sonnet.option_key, undefined);
  assert.equal(sonnet.ultracode, undefined);
  assert.deepEqual([...window.fwModelEfforts("Claude", "claude-sonnet-5-6")], ["Auto"]);
});

for (const source of ["object", "custom", "catalog"]) {
  for (const alias of ["claude", "anthropic"]) {
    test(`${source} discovery preserves effort limits for bare ${alias} overrides`, () => {
      const { ctx, document, state, window } = setup();
      let onSnapshot;
      document.getElementById = id => ({ id });
      state.composer = { provider: "Claude", model: "Auto", effort: "Auto" };
      ctx.syncComposerModelCascade = () => {};
      window.FWModelPanel = { mount(_el, cb) { onSnapshot = cb; return () => {}; } };
      vm.runInContext(
        section("  window.__fwReloadModelCatalog =", "  function createDefaultEnabledProviders()"),
        ctx
      );
      const id = "claude-opus-5-6";
      const efforts = ["low", "high"];
      const objectForm = source === "object";
      onSnapshot({
        data: {
          providers: objectForm ? { claudeAgent: { [id]: efforts } } : [],
          catalog: source === "catalog" ? [{ provider: "claudeAgent", id, supported_effort_levels: efforts }] : [],
        },
        providers: { providers: { claudeAgent: { enabled: true, models: objectForm ? [] : [id] } } },
        capabilities: {},
        custom: { providers: source === "custom" ? [{
          id: "claudeAgent", enabled: true, ingested_models: [{ id, supports_reasoning_effort: false }],
        }] : [] },
        registry: { models: [{ source: "user_custom", provider_id: alias, model_id: id }] },
      });
      const model = window.FW_T3_MODEL_CATALOG.find(m => m.provider === "Claude" && m.id === id);
      assert.deepEqual([...model.efforts], source === "custom" ? ["auto"] : efforts);
    });
  }
}

test("unavailable discovery preserves enabled siblings while disabled anthropic blocks Claude", () => {
  const { ctx, document, state, window } = setup();
  let onSnapshot = null;
  document.getElementById = id => ({ id });
  state.composer = { provider: "Claude", model: "Auto", effort: "Auto" };
  ctx.syncComposerModelCascade = () => {};
  window.FWModelPanel = {
    mount(_el, cb) {
      onSnapshot = cb;
      return () => {};
    },
  };
  vm.runInContext(
    section("  window.__fwReloadModelCatalog =", "  function createDefaultEnabledProviders()"),
    ctx
  );

  const snapshot = {
    data: { providers: [{ provider: "claudeAgent", available: false }] },
    providers: { providers: { claude: { enabled: true, models: ["claude-sonnet-5-6"] } } },
    registry: { models: [{ source: "user_custom", provider_id: "claude", model_id: "claude-opus-5-6" }] },
    capabilities: {}, custom: {},
  };
  onSnapshot(snapshot);
  assert.deepEqual([...window.FW_MODEL_CATALOG.Claude].sort(), ["Auto", "claude-opus-5-6", "claude-sonnet-5-6"]);
  snapshot.providers.providers.anthropic = { enabled: false };
  snapshot.data.providers = [{ provider: "claudeAgent", available: true, models: ["stale"] }];
  onSnapshot(snapshot);
  assert.deepEqual([...window.FW_MODEL_CATALOG.Claude], ["Auto"]);
  assert.equal(window.FW_T3_MODEL_CATALOG.some(m => m.provider === "Claude"), false);
  assert.equal(window.fwScheduleModels("claude").size, 1);
});
