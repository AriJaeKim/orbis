const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { test } = require("node:test");
const vm = require("node:vm");

const html = readFileSync(join(__dirname, "../web/index.html"), "utf8");
const start = html.indexOf("async function testAutoClassify()");
const end = html.indexOf("const headerRow =", start);
assert.ok(start > 0 && end > start);

async function classify(data, status = 200) {
  const toasts = [];
  const context = {
    window: { prompt: () => "  notes  " },
    fetch: async (url, options) => {
      assert.equal(url, "/v1/auto/classify");
      assert.equal(options.method, "POST");
      assert.deepEqual(JSON.parse(options.body), { prompt: "notes" });
      return { ok: status === 200, status, json: async () => data };
    },
    showToast: message => toasts.push(message),
  };
  await vm.runInNewContext(html.slice(start, end) + "testAutoClassify()", context);
  assert.equal(toasts.length, 1);
  return toasts[0];
}

test("Test Classify displays the suggested category and actual backend", async () => {
  assert.equal(await classify({
    suggested_category: "writing_comms", backend: "local_onnx",
    category: "stale", provider: "wrong",
  }), "Classified: writing_comms (local_onnx)");
  assert.equal(await classify({
    suggested_category: "general_chat", backend: "deterministic_heuristic",
  }), "Classified: general_chat (deterministic_heuristic)");
});

test("Test Classify handles partial responses and HTTP errors", async () => {
  assert.equal(await classify({ suggested_category: "review_qa" }), "Classified: review_qa");
  assert.equal(await classify({ backend: "local_onnx" }), "Classified: local_onnx");
  assert.equal(await classify(null), "Classified: ok");
  assert.equal(await classify(null, 503), "Classify failed (HTTP 503)");
});
