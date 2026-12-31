const assert = require("node:assert/strict");
const test = require("node:test");
const { readFileSync } = require("node:fs");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const script = readFileSync(require.resolve("../web/assets/trace_inspector.js"), "utf8");
const tick = () => new Promise(resolve => setImmediate(resolve));
const sample = {
  retention: { capacity: 1024, retained_count: 6, oldest: "09:10", newest: "09:12" },
  records: ["Cli", "Hook", "Mcp", "Daemon", "Peer", "Delegate"].map((hop, duration_ms) =>
    ({ trace_id: "000abc", hop, duration_ms })),
};

function setup(t, load) {
  const dom = new JSDOM("<main></main>", { runScripts: "outside-only" });
  const w = dom.window;
  w.eval(script);
  const root = w.document.querySelector("main");
  const panel = w.FWTraceInspector.mount(root, load);
  t.after(() => { panel.destroy(); w.close(); });
  return { root, panel, w };
}

function neutral(root) {
  assert.equal(root.querySelector(".green,.healthy,.ok,.success,[class*='-ok'],[data-status='ok']"), null);
}

test("groups six hops in order and shows retention window", async t => {
  const { root } = setup(t, async () => sample);
  await tick();
  const texts = selector => Array.from(root.querySelectorAll(selector), n => n.textContent);
  assert.deepEqual(texts("code"), ["000abc"]);
  assert.deepEqual(texts("dt"), ["cli", "hooks", "mcp", "http", "peer", "delegate"]);
  assert.deepEqual(texts("dd"), ["0 ms", "1 ms", "2 ms", "3 ms", "4 ms", "5 ms"]);
  assert.match(root.textContent, /6 retained \/ 1024 capacity/);
  assert.match(root.textContent, /Oldest: 09:10 · Newest: 09:12/);
});

test("bounds history to newest 50 traces", async t => {
  const traces = Array.from({ length: 55 }, (_, i) => ({ trace_id: String(i), spans: [] }));
  const { root } = setup(t, async () => ({ traces }));
  await tick();
  const ids = root.querySelectorAll("code");
  assert.equal(ids.length, 50);
  assert.equal(ids[0].textContent, "54");
  assert.equal(ids[49].textContent, "5");
});

test("loading, unknown and empty states stay neutral", async t => {
  const { root, panel } = setup(t, async () => ({ records: [{ trace_id: 123 }] }));
  assert.match(root.textContent, /Loading traces/);
  neutral(root);
  await tick();
  assert.match(root.textContent, /Trace history unknown/);
  assert.match(root.textContent, /unknown retained/);
  neutral(root);
  panel.destroy();
  const empty = setup(t, async () => ({ records: [] }));
  await tick();
  assert.match(empty.root.textContent, /No traces retained/);
  neutral(empty.root);
});

test("retry recovers from errors without exposing transport details", async t => {
  let calls = 0;
  const { root } = setup(t, async () => {
    if (++calls === 1) throw Error("private");
    return sample;
  });
  await tick();
  assert.equal(root.querySelector("[role=alert]").textContent, "Could not load trace history.");
  neutral(root);
  assert.equal(root.querySelector("button").textContent, "Retry");
  root.querySelector("button").click();
  await tick();
  assert.equal(root.querySelector("code").textContent, "000abc");
  assert.equal(calls, 2);
});

test("only copies on demand and handles missing clipboard", async t => {
  const { root, w } = setup(t, async () => sample);
  const writes = [];
  w.navigator.clipboard = { writeText: async id => writes.push(id) };
  await tick();
  const copy = root.querySelector("article button");
  const status = root.querySelector("article [role=status]");
  assert.deepEqual(writes, []);
  copy.click();
  await tick();
  assert.deepEqual(writes, ["000abc"]);
  assert.equal(status.textContent, "Trace ID copied.");
  delete w.navigator.clipboard;
  copy.click();
  await tick();
  assert.match(status.textContent, /copy the trace ID manually/);
  assert.equal(root.querySelector("code").textContent, "000abc");
});

test("untrusted IDs, labels and errors stay text, invalid latencies unknown", async t => {
  const trace_id = "<img src=x onerror=alert(1)>";
  const spans = [{ hop: "http", label: "<svg>", error: "<script>bad()</script>", duration_ms: -1 }];
  const { root } = setup(t, async () => ({ traces: [{ trace_id, spans }] }));
  await tick();
  assert.equal(root.querySelector("code").textContent, trace_id);
  assert.ok(root.textContent.includes("<svg> · unknown · <script>bad()</script>"));
  assert.equal(root.querySelector("img,svg,script"), null);
  neutral(root);
});

test("superseded and destroyed loads cannot update even detached content", async t => {
  const pending = [];
  const { root, panel } = setup(t, signal => new Promise((resolve, reject) => pending.push({ signal, resolve, reject })));
  const latest = panel.refresh();
  assert.ok(pending[0].signal.aborted);
  pending[1].resolve(sample);
  await latest;
  pending[0].reject(Error("stale"));
  await tick();
  assert.equal(root.querySelector("code").textContent, "000abc");
  const last = panel.refresh();
  const card = root.firstChild;
  panel.destroy();
  assert.ok(pending[2].signal.aborted);
  pending[2].resolve(sample);
  await last;
  assert.match(card.textContent, /Loading traces/);
  assert.equal(root.childNodes.length, 0);
  await panel.refresh();
  assert.equal(pending.length, 3);
});
