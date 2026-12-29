"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("./support/web_page.cjs").dashboardPage();

test("RAG refresh clears both panels and Apply never resubmits stale fields", async () => {
  const start = html.indexOf("  const RAG_ENGINE_LABELS = {");
  const source = html.slice(start, html.indexOf("  if (ragApplyBtn) {", start));
  const controls = {};
  const sent = [];
  const getElementById = id => id === "fwRagEngineGrid" ? null :
    (controls[id] ??= { value: "stale", addEventListener() {} });
  const data = {
    engine: "external_http", external_url: "", external_adapter: null,
    external_collection: "", external_api_key_env: null, external_timeout_ms: null, bge_model_dir: ""
  };
  const { load, apply } = vm.runInNewContext(source + "\n({ load: fetchRagEngine, apply: applyRagEngine })", {
    document: { getElementById }, setStatus() {}, toast() {},
    apiJsonLive: async () => ({ ok: true, data }),
    apiJson: async (path, options) => {
      sent.push(JSON.parse(options.body));
      return { ok: true, data: { ok: true, engine: "external_http", external_timeout_ms: 0 } };
    }
  });
  await load();
  for (const prefix of ["fwRag", "fwEngineRag"]) {
    const url = controls[prefix === "fwRag" ? "fwRagEngineCustomUrl" : "fwEngineRagCustomUrl"];
    assert.equal(url.value, "");
    for (const field of ["ExternalAdapter", "ExternalCollection", "ExternalApiKeyEnv", "ExternalTimeoutMs", "BgeModelDir"]) {
      assert.equal(controls[prefix + field].value, "", prefix + field);
    }
    url.value = "http://127.0.0.1:6333";
  }
  await apply("external_http", true);
  assert.deepEqual(sent, [{ engine: "external_http", external_url: "http://127.0.0.1:6333" }]);
  assert.equal(controls.fwRagExternalTimeoutMs.value, "0");
  assert.equal(controls.fwEngineRagExternalTimeoutMs.value, "0");
  assert.equal(controls.fwRagEngineCustomUrl.value, "http://127.0.0.1:6333", "omitted fields are preserved");
});
