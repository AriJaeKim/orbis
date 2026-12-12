const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require.resolve("../web/index.html"), "utf8");
const [, script] = html.match(/<script id="fwRagVisualScript">([\s\S]*?)<\/script>/);

function setup(result) {
  const requests = [];
  const nodes = [];
  const createElement = () => {
    const node = {
      value: "", dataset: {}, setAttribute() {}, append() {}, replaceChildren() {},
      addEventListener(name, fn) { this[name] = fn; }
    };
    nodes.push(node);
    return node;
  };
  const window = {};
  const document = { readyState: "loading", addEventListener() {}, getElementById: () => true, createElement };
  const fetch = async (url, options) => {
    const method = options.method || "GET";
    requests.push([method, url]);
    const job = method === "POST" ? { id: 1, state: "running" } : result;
    const fresh = requests.length > 1 && result.state === "complete";
    const contents = {
      available: true, updated_at: fresh ? new Date().toISOString() : "2001-01-01",
      collections: [{ name: "example", model: "org/test-model", dimensions: 384 }]
    };
    return { ok: true, json: async () => url.includes("contents") ? contents : job };
  };
  vm.runInNewContext(script, { window, document, fetch, AbortController, clearTimeout,
    setTimeout(fn, ms) { if (ms === 1000) queueMicrotask(fn); } });
  const card = window.FW_RAG_VISUAL.mountFleet(createElement());
  const byText = text => nodes.find(n => n.textContent === text);
  return { card, requests, byText, nodes };
}

test("Refresh only reads status, rebuild polls then loads the committed timestamp", async () => {
  const { card, requests, byText } = setup({ id: 1, state: "complete", symbols: 42 });
  await card.load();
  const badge = byText("Stale");
  assert.ok(byText("org/test-model") && byText("384-d"));
  await byText("Refresh").click();
  assert.deepEqual(requests.map(r => r[0]), ["GET", "GET"]);
  const button = byText("Rebuild Index");
  const pending = button.click();
  assert.equal(button.disabled, true);
  await pending;
  assert.deepEqual(requests.slice(2), [
    ["POST", "/api/rag/rebuild"], ["GET", "/api/rag/rebuild"], ["GET", "/api/rag/contents?refresh=1"]
  ]);
  assert.equal(badge.textContent, "Healthy");
  assert.ok(byText("Search index rebuilt - 42 stored symbols"));
  assert.equal(button.disabled, false);
});

test("rebuild failure reports the reason and preserves stale status", async () => {
  const { card, byText } = setup({ id: 1, state: "failed", error: "index_busy_or_unwritable" });
  await card.load();
  await byText("Rebuild Index").click();
  assert.ok(byText("Rebuild failed - index_busy_or_unwritable"));
  assert.ok(byText("Stale"));
});

test("Sync Files polls once per job and refreshes after commit", async () => {
  const { requests, byText } = setup({ id: 1, state: "complete", files_updated: 2,
    files_skipped_unchanged: 4, symbols_indexed: 10 });
  const sync = byText("Sync Files");
  const rebuild = byText("Rebuild Index");
  const done = sync.click();
  assert.ok(sync.disabled && rebuild.disabled);
  await done;
  assert.deepEqual(requests, [["POST", "/api/rag/sync"], ["GET", "/api/rag/sync"],
    ["GET", "/api/rag/contents?refresh=1"]]);
  assert.ok(byText("Synced 2 files, 4 unchanged, 10 symbols indexed"));
  assert.ok(!sync.disabled && !rebuild.disabled);
});

test("failed sync leaves the last committed contents visible", async () => {
  const { card, requests, byText } = setup({ id: 1, state: "failed", error: "sync_timeout" });
  await card.load();
  await byText("Sync Files").click();
  assert.ok(byText("Sync failed - sync_timeout"));
  assert.ok(byText("Stale"));
  assert.equal(requests.length, 3);
});
