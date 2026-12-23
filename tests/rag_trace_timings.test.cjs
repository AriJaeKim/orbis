const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require.resolve("../web/index.html"), "utf8");
const script = html.match(/const RAG_TRACE_UI = [\s\S]*?window\.fwCreateRagTraceCard = fwCreateRagTraceCard;/)[0];

function createElement(tag) {
  return {
    tag, children: [], setAttribute() {}, addEventListener() {},
    append(...nodes) { this.children.push(...nodes); },
    appendChild(node) { this.children.push(node); },
    set innerHTML(_) { assert.fail("Trace content must use textContent"); }
  };
}
const window = {};
vm.runInNewContext(script, { window, document: { createElement } });

function render(stage_timings) {
  const trace = { engine: "local", status: "ok", hits: 1, latency_ms: 12, injected_bytes: 42 };
  if (stage_timings !== undefined) trace.stage_timings = stage_timings;
  const card = window.fwCreateRagTraceCard(trace);
  assert.equal(card.tag, "details");
  const body = card.children.find(node => node.className === "fw-rag-trace-body");
  function lines(node) {
    return node.textContent === undefined ? node.children.flatMap(lines) : [node.textContent];
  }
  return lines(body);
}

test("hybrid trace shows measured stages in order, independently of latency", () => {
  const lines = render({ vector_mode: "hybrid_rrf", lexical_ms: 7, vector_ms: 3, fusion_ms: 1, total_ms: 11 });
  assert.ok(lines.includes("Hybrid RRF"));
  assert.ok(lines.includes("Stages: lexical 7ms · vector 3ms · fusion 1ms · total 11ms"));
});

test("lexical fallback translates reasons and preserves zero while skipping missing stages", () => {
  for (const [code, reason] of Object.entries({
    no_query_embedding: "no query embedding", embedder_unavailable: "embedder offline",
    no_collection: "no vector index", search_failed: "vector search failed",
    stage_timeout: "stage timeout", provider_failed: "provider failed",
    worker_saturated: "workers saturated"
  })) {
    const lines = render({ vector_mode: "lexical_fallback", vector_fallback_reason: code,
      lexical_ms: 0, vector_ms: null, fusion_ms: -1, total_ms: 4 });
    assert.ok(lines.includes("Lexical fallback (" + reason + ")"));
    assert.ok(lines.includes("Stages: lexical 0ms · total 4ms"));
  }
});

test("legacy and invalid telemetry leave the existing details intact", () => {
  const legacy = render();
  assert.ok(legacy.includes("injected: 42 B"));
  assert.doesNotMatch(legacy.join(" "), /undefined|NaN|Stages:|Hybrid|fallback/);
  assert.deepEqual(render(null), legacy);
  assert.deepEqual(render({ vector_mode: "unknown", lexical_ms: "7", vector_ms: NaN, total_ms: Infinity }), legacy);
  const unknown = render({ vector_mode: "lexical_fallback", vector_fallback_reason: "<img>" });
  assert.ok(unknown.includes("Lexical fallback"));
  assert.doesNotMatch(unknown.join(" "), /<img>|Stages:/);
});

test("skipped traces retain the exact reason in the summary", () => {
  const card = window.fwCreateRagTraceCard({ rag_engine: "none", rag_status: "skipped",
    rag_hits: 0, rag_latency_ms: 0, rag_reason: "casual_chat_no_repo_cue" });
  assert.match(card.children[0].children[0].children[1].textContent, /casual_chat_no_repo_cue/);
});

test("Copy Trace keeps the retrieval mode and measured stage times", () => {
  let copied = "";
  const context = { window: {}, navigator: { clipboard: { writeText: (t) => { copied = t; return Promise.resolve(); } } } };
  context.window.setTimeout = () => {};
  const clicks = [];
  context.document = { createElement: (tag) => Object.assign(createElement(tag), { addEventListener(name, fn) { if (name === "click") clicks.push(fn); } }) };
  vm.runInNewContext(script, context);
  const copy = (stage_timings) => {
    context.window.fwCreateRagTraceCard({ engine: "local", status: "ok", stage_timings });
    clicks.at(-1)({ stopPropagation() {} });
    return copied.split("\n");
  };
  const lines = copy({ vector_mode: "lexical_fallback", vector_fallback_reason: "stage_timeout", lexical_ms: 0, total_ms: 9 });
  assert.ok(lines.includes("retrieval_mode=Lexical fallback (stage timeout)"));
  assert.ok(lines.includes("stages: lexical 0ms · total 9ms"));
  assert.doesNotMatch(copy(undefined).join("\n"), /retrieval_mode|stages:/);
});
