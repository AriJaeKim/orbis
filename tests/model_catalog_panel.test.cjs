const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const panel = require("../web/assets/model_catalog_panel.js");

function server(t, routes) {
  const calls = [];
  t.mock.method(globalThis, "fetch", async (url, init) => {
    const key = init.method + " " + url;
    const body = init.body && JSON.parse(init.body);
    calls.push({key, body});
    assert.equal(init.credentials, "same-origin");
    assert.equal(init.redirect, "error");
    const handler = routes[key];
    if (!handler) throw new Error("Unexpected " + key);
    const data = typeof handler === "function" ? handler(body) : handler;
    return {ok: !data.error, status: data.error ? 503 : 200, json: async () => data};
  });
  return calls;
}

function dom() {
  const elements = [];
  const doc = {
    createElement(tag) {
      const node = {tag, ownerDocument: doc, children: [], style: {}, value: "",
        setAttribute(k, v) { this[k] = v; },
        getAttribute(k) { return this[k]; },
        append(...children) { this.children.push(...children); },
        replaceChildren(...children) { this.children = children; this.value = children[0]?.value || ""; }
      };
      elements.push(node);
      return node;
    }
  };
  const get = label => elements.find(n => n["aria-label"] === label || n.textContent === label || n.tag === label);
  return {root: doc.createElement("main"), get, elements};
}

function fixtures() {
  return {
    "GET /v1/models/catalog": {providers: [{provider: "codex", available: true, source: "cached", models: [{id:"cloud"}]}]},
    "GET /v1/providers": {providers: {freehand:{enabled:true,models:["sketch"]}}},
    "GET /v1/providers/capabilities": {profiles: []},
    "GET /v1/providers/custom": {providers: [{id:"lab", display_name:"Lab", default_model:"qwen4:latest", base_url:"http://localhost"}]},
    "GET /v1/models/registry": {models: []},
    "GET /v1/colab/status": {status:"unknown"},
    "GET /v1/colab/pacing": {coverage_complete:false,remaining_cu:0},
    "GET /api/local-llm/status": {status:"stopped"}
  };
}

test("catalog, custom endpoints, harnesses and provider families remain distinct", async t => {
  const routes = fixtures();
  const calls = server(t, routes);
  const errors = [];
  const {data, providers, custom, registry} = await panel.loadCatalog(false, errors);
  assert.deepEqual(errors, []);
  assert.equal(calls.at(-1).key, "GET /v1/models/registry");
  const groups = panel.inventory(data, providers, custom, registry, new Map([["cli", "local"]]));
  for (const key of ["claudeAgent", "codex", "antigravity", "colab", "qwen4", "ollama", "bonsai", "freehand", "lab", "cli"]) {
    assert.ok(groups.has(key), key);
  }
  assert.ok(groups.get("cli").models.has("local"));
  assert.ok(groups.get("codex").models.has("cloud"));
  assert.ok(groups.get("freehand").models.has("sketch"));
  assert.equal(groups.get("lab").endpoint, "http://localhost");
  assert.equal(groups.get("bonsai").state, undefined);
});

test("mounted editor creates, updates and probes a provider-scoped tagged model", async t => {
  const routes = fixtures();
  const store = routes["GET /v1/models/registry"];
  routes["POST /v1/models/registry"] = body => {
    store.models = [{...body, source:"user_custom"}];
    return store.models[0];
  };
  routes["PUT /v1/models/registry/qwen4:latest?provider_id=ollama"] = routes["POST /v1/models/registry"];
  routes["POST /v1/models/probe"] = {error:{code:"model_probe_unavailable"}};
  const calls = server(t, routes);
  const {root, get, elements} = dom();
  const snapshots = [];
  const reload = panel.mount(root, data => snapshots.push(data));
  await reload();
  get("Provider").value = "ollama";
  get("Provider").onchange();
  get("Model ID").value = "qwen4:latest";
  await get("Save model").onclick();
  assert.equal(get("Model ID").readOnly, true);
  get("Family").value = "qwen";
  get("Capabilities (JSON)").value = '{"supports_tools":true}';
  await get("Save model").onclick();
  assert.equal(snapshots.length, 3);
  assert.deepEqual(store.models[0].capabilities, {supports_tools:true});
  assert.equal(store.models[0].family, "qwen");
  assert.equal(store.models[0].provider_id, "ollama");
  await get("Probe model").onclick();
  assert.deepEqual(calls.at(-1).body, {provider_id:"ollama", model_id:"qwen4:latest"});
  assert.match(elements.find(e => e.role === "status").textContent, /model_probe_unavailable/);
  assert.throws(() => panel.saveModel({provider_id:"lab", model_id:"../probe"}, true), /Invalid/);
});

test("refresh is explicit and discovery failure does not mask registry data", async t => {
  const calls = server(t, {...fixtures(), "POST /v1/models/refresh": {error:"unavailable"}});
  const errors = [];
  const result = await panel.loadCatalog(true, errors);
  assert.deepEqual(calls[0], {key:"POST /v1/models/refresh", body:{}});
  assert.equal(result.data, null);
  assert.deepEqual(result.registry, {models:[]});
  assert.match(errors[0], /unavailable/);
});

test("runtime check uses the daemon, shows partial failure and preserves measured zero", async t => {
  const routes = fixtures();
  routes["GET /v1/colab/probe"] = {status:"running", endpoint_url:"http://localhost", endpoint_health:"unverified", daily_settled_cu:0};
  routes["GET /api/local-llm/status"] = {error:"local_llm_busy"};
  const calls = server(t, routes);
  const {root, get, elements} = dom();
  panel.mount(root, () => {});
  await get("Check notebook runtime").onclick();
  const output = elements.find(e => e.style.whiteSpace === "pre-line").textContent;
  assert.match(output, /localhost.*unverified/);
  assert.match(output, /Planning balance · unknown · today 0 CU/);
  assert.match(output, /local_llm_busy/);
  assert.equal(calls.length, 3);
  assert.equal(panel.pacing({coverage_complete:false,remaining_cu:0}), null);
  assert.equal(panel.pacing({remaining_cu:0}).remaining_cu, 0);
  assert.equal(panel.pacing({remaining_cu:0}).daily_used_pct, null);
});

test("provider form writes only daemon upsert fields and round trips kind", () => {
  for (const [preset, kind] of Object.entries({"llama.cpp":"llamacpp","custom-cli":"custom_cli",
    "openai-compatible":"openai_compatible","anthropic-compatible":"anthropic_compatible",ollama:"ollama"})) {
    const value = panel.providerPayload({id:"test",name:"Cluster",preset,endpoint:"http://localhost"});
    assert.deepEqual(value, {id:"test",display_name:"Cluster",kind,base_url:"http://localhost",api_key_env:null,default_model:null});
    assert.equal(panel.presetFor(kind), preset);
  }
});

test("dashboard mounts the bundled panel with no legacy Colab or catalog calls", () => {
  const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
  assert.match(html, /src="assets\/model_catalog_panel.js"/);
  assert.match(html, /FWModelPanel\?\.mount\(document.getElementById\("modelCatalogPanel"\)/);
  assert.doesNotMatch(html, /["']\/api\/(?:colab|models)\b/);
});
test("24/7 requires a confirmed PATCH and leaves failed state visible", async t => {
  const routes = fixtures();
  routes["GET /v1/colab/probe"] = {status:"running", always_active:false};
  routes["PATCH /v1/colab/settings"] = {always_active:false};
  const calls = server(t, routes);
  const {root, get, elements} = dom();
  panel.mount(root, () => {});
  await get("Check notebook runtime").onclick();
  const warm = get("24/7 off");
  await warm.onclick();
  assert.deepEqual(calls.at(-1), {key:"PATCH /v1/colab/settings", body:{always_active:true}});
  assert.match(elements.find(e => e.role === "status").textContent, /not confirmed/);
  assert.equal(warm.textContent, "24/7 off");
  routes["PATCH /v1/colab/settings"] = {always_active:true};
  await warm.onclick();
  assert.equal(warm.textContent, "24/7 on");
});

test("local runtime sends the scoped bearer only for managed actions", async () => {
  const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
  const source = html.slice(html.indexOf("function initLocalLlmControls()"), html.indexOf("function renderLiveTailscaleStatus"));
  const controls = new Map(), calls = [];
  function byId(id) {
    if (!controls.has(id)) controls.set(id, {
      addEventListener(event, fn) { this[event] = fn; },
      closest() { return byId("details"); },
      querySelector() { return byId("save"); },
      getClientRects() { return [{}]; }
    });
    return controls.get(id);
  }
  let managed = false;
  let profile = {model_name:"qwen4-35b-a3b-colibri", model_label:"Qwen4 35B A3B · Colibri", port:8096};
  const fetch = async (url, options) => {
    calls.push([url, options.method, options.headers?.Authorization]);
    if (url.endsWith("/start")) managed = true;
    if (url.endsWith("/stop")) managed = false;
    return {ok:true, headers:{get:() => "scoped"}, json:async () => ({
      ...profile, status:managed ? "running" : "stopped", managed_pid:managed ? 1 : null
    })};
  };
  const form = byId("localLlmForm");
  form.elements = Object.fromEntries(["binary_path","model_path","host","port","alias","extra_args"].map(k => [k,{value:""}]));
  require("node:vm").runInNewContext(source + ";initLocalLlmControls()", {
    $:byId, document:{hidden:false}, fetch, buildAuxFetchInit:() => ({}), fwVisibleInterval() {}
  });
  const settle = () => new Promise(resolve => setImmediate(resolve));
  await settle();
  const summary = byId("localLlmSummary");
  assert.equal(summary.textContent, "Qwen4 35B A3B · Colibri · Port 8096");
  assert.equal(summary.title, profile.model_name);
  assert.match(panel.summary({}, {}, profile), /Qwen4 35B A3B · Colibri/);
  for (const action of ["start", "stop"]) {
    await byId("localLlmToggle").click();
    await settle();
    assert.deepEqual(calls.at(-2), ["/api/local-llm/" + action, "POST", "Bearer scoped"]);
  }
  profile = {can_start:false, message:"Incomplete Colibri installation."};
  form.submit({preventDefault() {}});
  await settle();
  assert.equal(byId("localLlmToggle").disabled, true);
  assert.equal(summary.textContent, profile.message);
  assert.equal(summary.title, "");
  assert.deepEqual(calls.at(-2), ["/api/local-llm/config", "PUT", "Bearer scoped"]);
  assert.deepEqual(calls.at(-1), ["/api/local-llm/status", undefined, undefined]);
});

test("Colab balances and allocations stay independent", () => {
  assert.equal(panel.pacing({banked_cu:7, total_cu:100}).total_cu, 100);
  assert.equal(panel.pacing({banked_cu:7}).total_cu, null);
  assert.match(panel.summary({}, {total_cu:100}, {}).toString(), /Planning balance .*unknown/);
  assert.match(panel.summary({}, {remaining_cu:0, banked_cu:7}, {}).toString(), /Planning balance .*0 CU/);
});
test("daily cap uses only confirmed Colab runtime settings", () => {
  const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
  assert.match(html, /const serverCu = window\.__fwColabRuntime\?\.daily_cu_cap;/);
  assert.doesNotMatch(html, /savedCapCu : .*info\.cap_cu/);
  assert.match(html, /cuInput\.placeholder = "\?"/);
  assert.doesNotMatch(html, /togData\?\.provider_pacing\?\.colab\?\.daily_cu_cap/);
});
