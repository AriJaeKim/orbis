"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const html = require("./support/web_page.cjs").dashboardPage();

function setup(t, apiJsonLive, apiJson) {
  const start = html.indexOf("  const RAG_ENGINE_LABELS = {");
  const source = html.slice(start, html.indexOf("  if (ragApplyBtn) {", start));
  const dom = new JSDOM(`
    <div id="fwRagEngineCustomRow"><input id="fwRagEngineCustomUrl"></div>
    <select id="fwEngineRagEngineSelect">
      <option value="external_http">External</option><option value="off">Off</option>
    </select>
    <input id="fwEngineRagCustomUrl">
  `);
  t.after(() => dom.window.close());
  const { document } = dom.window;
  const { load, apply } = vm.runInNewContext(source + "\n({ load: fetchRagEngine, apply: applyRagEngine })", {
    document, setStatus() {}, toast() {}, apiJsonLive, apiJson
  });
  return { load, apply, field: id => document.getElementById(id) };
}

const panels = ["fwRag", "fwEngineRag"];

test("RAG refresh clears both panels and Apply never resubmits stale fields", async t => {
  const sent = [];
  const data = {
    engine: "external_http", external_url: "", external_adapter: null,
    external_collection: "", external_api_key_env: null, external_timeout_ms: null, bge_model_dir: "",
    send_local_bge_query_vector: false
  };
  const { load, apply, field } = setup(t, async () => ({ ok: true, data }), async (path, options) => {
    sent.push(JSON.parse(options.body));
    return { ok: true, data: { ok: true, engine: "external_http", external_timeout_ms: 0 } };
  });
  const inputs = ["fwRagEngineCustomUrl", "fwEngineRagCustomUrl"];
  for (const prefix of panels) {
    for (const name of ["ExternalCollection", "ExternalApiKeyEnv", "ExternalTimeoutMs", "BgeModelDir"]) {
      inputs.push(prefix + name);
    }
  }
  for (const id of inputs) field(id).value = "1234";
  for (const prefix of panels) field(prefix + "SendBgeVec").checked = true;
  await load();
  for (const id of inputs) assert.equal(field(id).value, "", id);
  for (const prefix of panels) assert.equal(field(prefix + "SendBgeVec").checked, false);
  field("fwEngineRagCustomUrl").value = "http://127.0.0.1:6333";
  await apply("external_http", true);
  assert.deepEqual(sent, [{
    engine: "external_http", external_url: "http://127.0.0.1:6333", external_adapter: "generic",
    send_local_bge_query_vector: false
  }]);
  for (const prefix of panels) assert.equal(field(prefix + "ExternalTimeoutMs").value, "0");
  assert.equal(field("fwEngineRagCustomUrl").value, "http://127.0.0.1:6333", "omitted fields are preserved");
});

test("both adapter selects keep a valid default on load and after leaving external HTTP", async t => {
  const { load, apply, field } = setup(t,
    async () => ({ ok: true, data: { engine: "external_http", external_adapter: null } }),
    async () => ({ ok: true, data: { ok: true, engine: "off", external_adapter: "" } }));
  const adapters = panels.map(prefix => field(prefix + "ExternalAdapter"));
  function checkDefaults() {
    for (const select of adapters) {
      assert.ok(select.selectedIndex >= 0, select.id);
      assert.equal(select.value, "generic");
    }
  }
  await load();
  checkDefaults();
  for (const select of adapters) select.value = "chroma";
  await apply("off", false);
  checkDefaults();
});

for (const operation of ["Apply", "refresh"]) {
  test(`delayed RAG ${operation} preserves edits and clears untouched fields`, async t => {
    let respond;
    const pending = new Promise(resolve => { respond = resolve; });
    const { load, apply, field } = setup(t, () => pending, () => pending);
    for (const prefix of panels) field(prefix + "ExternalCollection").value = "old";
    const request = operation === "Apply" ? apply("external_http", true) : load();
    const engine = field("fwEngineRagEngineSelect");
    engine.value = "off";
    engine.dispatchEvent(new engine.ownerDocument.defaultView.Event("change"));
    field("fwEngineRagExternalCollection").value = "edited-during-save";
    field("fwRagExternalAdapter").value = "qdrant";
    respond({ ok: true, data: {
      ok: true, engine: "external_http", external_collection: null, external_adapter: null
    } });
    await request;
    assert.equal(engine.value, "off");
    assert.equal(field("fwEngineRagExternalCollection").value, "edited-during-save");
    assert.equal(field("fwRagExternalCollection").value, "");
    assert.equal(field("fwRagExternalAdapter").value, "qdrant");
    assert.equal(field("fwEngineRagExternalAdapter").value, "generic");
  });
}
