const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require.resolve("../web/index.html"), "utf8");
const [, script] = html.match(/<script id="fwRagVisualScript">([\s\S]*?)<\/script>/);

function setup(handler) {
  const requests = [];
  const createElement = (tag) => ({
    tag, value: "", dataset: {}, attrs: {}, children: [],
    setAttribute(key, value) { this.attrs[key] = value; },
    append(...children) { children.forEach((child) => { child.parent = this; }); this.children.push(...children); },
    replaceChildren(...children) { this.children = []; this.append(...children); },
    addEventListener(name, fn) { this[name] = fn; }
  });
  const document = { readyState: "loading", addEventListener() {}, getElementById: () => true, createElement };
  const window = {};
  const fetch = async (url, options) => {
    const body = options.body ? JSON.parse(options.body) : undefined;
    requests.push({ method: options.method, url, body });
    const [status, json] = await handler(requests.at(-1));
    return { status, ok: status === 200, json: async () => json };
  };
  vm.runInNewContext(script, { window, document, fetch, AbortController, clearTimeout, setTimeout });
  const host = createElement("div");
  window.FW_RAG_VISUAL.mountFleet(host);
  function* descendants(node) {
    yield node;
    for (const child of node.children) yield* descendants(child);
  }
  const find = (predicate) => Array.from(descendants(host)).find(predicate);
  const text = (value) => find((node) => node.textContent === value);
  const label = (value) => find((node) => node.attrs["aria-label"] === value);
  const submit = (input, value) => {
    input.value = value;
    return input.parent.submit({ preventDefault() {} });
  };
  return { requests, find, text, label, submit };
}

test("query renders text-only hits with source, symbol, kind, score and timing", async () => {
  const { requests, text, label, submit } = setup(() => [200, {
    ok: true, total_ms: 9, hits: [{
      path: "/workspace/demo/lib.rs", symbol: "demo", kind: "function", source: "repo",
      score: 1.25, snippet: "<img src=invalid>"
    }]
  }]);
  const pending = submit(label("Search the local index"), " demo ");
  assert.equal(text("Run Query").disabled, true);
  await pending;
  assert.deepEqual(requests, [{ method: "POST", url: "/v1/rag/query", body: { query: "demo" } }]);
  for (const value of ["/workspace/demo/lib.rs", "demo", "function", "repo", "Score 1.25", "9 ms", "<img src=invalid>"]) {
    assert.ok(text(value), value);
  }
  assert.equal(text("<img src=invalid>").tag, "div");
  assert.equal(text("Run Query").disabled, false);
});

test("empty, unavailable, and failed queries have distinct states", async () => {
  const responses = [
    [200, { ok: true, total_ms: 2, hits: [] }],
    [503, { error: { code: "rag_query_unavailable" } }],
    [500, { error: { code: "internal_error" } }]
  ];
  const { requests, label, submit, text } = setup(() => responses.shift());
  await submit(label("Search the local index"), " ");
  assert.ok(text("Enter a search query."));
  assert.equal(requests.length, 0);
  for (const message of ["No matches found.", "The local index is unavailable.", "The search failed. Try again."]) {
    await submit(label("Search the local index"), "demo");
    assert.ok(text(message));
  }
  assert.equal(text("2 ms"), undefined);
});

test("source editor keeps the last confirmed lists and draft input on a failed save", async () => {
  let policy = { pc_roots: ["/workspace/demo"], excluded_paths: [] };
  const { requests, find, label, submit, text } = setup(({ method, body }) => {
    if (method === "GET") return [200, { ok: true, policy }];
    if (body.pc_roots.includes("relative")) return [400, { error: { code: "invalid_pc_path" } }];
    policy = body;
    return [200, { ok: true, policy }];
  });
  const manager = find((node) => node.tag === "details");
  assert.equal(label("Folder to search").disabled, true);
  manager.open = true;
  await manager.toggle();
  assert.deepEqual(requests[0], { method: "GET", url: "/v1/rag/policy", body: undefined });
  assert.ok(text("/workspace/demo"));

  await submit(label("Path to exclude"), "/workspace/scratch");
  await submit(label("Folder to search"), "/workspace/example");
  assert.deepEqual(requests[2].body, {
    pc_roots: ["/workspace/demo", "/workspace/example"], excluded_paths: ["/workspace/scratch"]
  });
  await label("Remove /workspace/demo").click();
  assert.equal(text("/workspace/demo"), undefined);
  assert.ok(text("/workspace/example"));
  await submit(label("Folder to search"), "relative");
  assert.ok(text("Use an absolute path without drive roots, parent steps, or links."));
  assert.ok(text("/workspace/example") && text("/workspace/scratch"));
  assert.equal(text("relative"), undefined);
  assert.equal(label("Folder to search").value, "relative");
});

