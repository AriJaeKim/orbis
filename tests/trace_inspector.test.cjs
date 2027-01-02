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

test("discloses non-zero exit codes and collapsible stderr while keeping zero exit codes quiet", async t => {
  const traces = [{
    trace_id: "trace-exit-stderr",
    spans: [
      { hop: "cli", label: "cargo check", duration_ms: 18, exit_code: 0 },
      {
        hop: "cli",
        label: "cargo test",
        duration_ms: 420,
        exit_code: 101,
        stderr: "error[E0308]: mismatched types\n  --> src/lib.rs:14:9",
      },
      {
        kind: "tool_call",
        tool_name: "run_shell",
        exitCode: -9,
      },
    ],
  }];
  const { root } = setup(t, async () => ({ traces }));
  await tick();
  neutral(root);

  const badges = Array.from(root.querySelectorAll(".fw-trace-exit-badge"));
  assert.deepEqual(badges.map(b => b.textContent), ["exit 101", "exit -9"]);
  assert.deepEqual(badges.map(b => b.dataset.exitCode), ["101", "-9"]);

  const toggle = root.querySelector(".fw-trace-stderr-toggle");
  const pre = root.querySelector(".fw-trace-stderr-body");
  assert.ok(toggle && pre);
  assert.equal(toggle.getAttribute("aria-expanded"), "false");
  assert.equal(toggle.getAttribute("aria-controls"), pre.id);
  assert.equal(toggle.textContent, "Show stderr");
  assert.equal(pre.hidden, true);
  assert.equal(pre.textContent, "error[E0308]: mismatched types\n  --> src/lib.rs:14:9");

  toggle.click();
  assert.equal(toggle.getAttribute("aria-expanded"), "true");
  assert.equal(toggle.textContent, "Hide stderr");
  assert.equal(pre.hidden, false);

  toggle.click();
  assert.equal(toggle.getAttribute("aria-expanded"), "false");
  assert.equal(toggle.textContent, "Show stderr");
  assert.equal(pre.hidden, true);
});

test("clips long thinking blocks on word boundaries with accessible aria-expanded toggle", async t => {
  const shortThinking = "Short route check fits on one line without clipping.";
  const longWords = Array.from({ length: 48 }, (_, i) => `step${i + 1}-verification`).join(" ");
  const unbroken = "🧠".repeat(260);
  const traces = [{
    trace_id: "trace-thinking",
    thinking: shortThinking,
    spans: [
      { kind: "thinking", detail: longWords },
      { type: "reasoning", summary: unbroken },
    ],
  }];
  const { root } = setup(t, async () => ({ traces }));
  await tick();
  neutral(root);

  const blocks = Array.from(root.querySelectorAll(".fw-trace-thinking"));
  assert.equal(blocks.length, 3);

  // Short block renders directly with no toggle button.
  assert.equal(blocks[0].querySelector(".fw-trace-thinking-text").textContent, shortThinking);
  assert.equal(blocks[0].querySelector(".fw-trace-thinking-toggle"), null);

  // Long multi-word block clips on a clean word boundary with ellipsis and toggles full text.
  const wordText = blocks[1].querySelector(".fw-trace-thinking-text");
  const wordBtn = blocks[1].querySelector(".fw-trace-thinking-toggle");
  assert.ok(wordBtn);
  assert.equal(wordBtn.getAttribute("aria-expanded"), "false");
  assert.equal(wordBtn.getAttribute("aria-controls"), wordText.id);
  assert.equal(wordBtn.textContent, "Expand thinking");
  const clippedPreview = wordText.textContent;
  assert.ok(clippedPreview.endsWith("…"));
  assert.ok(clippedPreview.length <= 241);
  assert.match(clippedPreview, /step\d+-verification…$/);

  wordBtn.click();
  assert.equal(wordBtn.getAttribute("aria-expanded"), "true");
  assert.equal(wordBtn.textContent, "Collapse thinking");
  assert.equal(wordText.textContent, longWords);

  wordBtn.click();
  assert.equal(wordBtn.getAttribute("aria-expanded"), "false");
  assert.equal(wordBtn.textContent, "Expand thinking");
  assert.equal(wordText.textContent, clippedPreview);

  // Surrogate-pair unbroken string never splits an emoji code point.
  const emojiText = blocks[2].querySelector(".fw-trace-thinking-text");
  const emojiBtn = blocks[2].querySelector(".fw-trace-thinking-toggle");
  assert.equal(Array.from(emojiText.textContent).length, 241);
  assert.equal(emojiText.textContent, `${"🧠".repeat(240)}…`);
  assert.ok(!emojiText.textContent.includes("\uFFFD"));
  emojiBtn.click();
  assert.equal(emojiText.textContent, unbroken);
});

test("renders concise inline tool-call args and delegate previews with narrow-safe layout", async t => {
  const longPrompt =
    "Audit web trace inspector stderr disclosures, expandable thinking clips, and responsive mobile wrapping across narrow drawers";
  const traces = [{
    trace_id: "trace-args-delegate",
    spans: [
      {
        hop: "mcp",
        tool_name: "read_file",
        duration_ms: 9,
        args: { path: "web/assets/trace_inspector.js", start_line: 1, end_line: 120 },
      },
      {
        kind: "tool_call",
        tool_name: "run_tests",
        arguments: JSON.stringify({ suite: "web", bail: false }),
      },
      {
        hop: "delegate",
        tool_name: "t3-code.delegate_task",
        duration_ms: 610,
        args: {
          target: { providerInstanceId: "codex", model: "gpt-6.3-astra" },
          role: "review",
          task: longPrompt,
          isolation: "worktree",
        },
        child_thread_id: "del_review_01",
      },
    ],
  }];
  const { root } = setup(t, async () => ({ traces }));
  await tick();
  neutral(root);

  // First button inside article remains "Copy trace ID".
  assert.equal(root.querySelector("article button").textContent, "Copy trace ID");

  const argsPreviews = Array.from(root.querySelectorAll(".fw-trace-args-preview"), n => n.textContent);
  assert.equal(argsPreviews.length, 3);
  assert.match(argsPreviews[0], /args: path="web\/assets\/trace_inspector\.js", start_line=1, end_line=120/);
  assert.equal(argsPreviews[1], 'args: suite="web", bail=false');
  // Delegate prompt/target/role keys are not duplicated in args preview, while extra options remain visible.
  assert.equal(argsPreviews[2], 'args: isolation="worktree"');

  const del = root.querySelector(".fw-trace-delegate-preview");
  assert.ok(del);
  assert.match(del.textContent, /→ codex\/gpt-6\.3-astra/);
  assert.match(del.textContent, /role: review/);
  assert.match(del.textContent, /"Audit web trace inspector stderr disclosures,.*…"/);
  assert.match(del.textContent, /child: del_review_01/);

  // Narrow / mobile layout safeguards: grid and flex children permit shrinking & wrapping.
  const grid = root.querySelector("dl");
  const step = root.querySelector(".fw-trace-step");
  assert.match(grid.style.gridTemplateColumns, /min\(100%,\s*7rem\)/);
  assert.equal(step.style.flexWrap, "wrap");
  assert.match(step.style.minWidth, /^0(?:px)?$/);
  assert.equal(del.style.overflowWrap, "anywhere");
});

test("supports flat records, string CLI args, nested result diagnostics, and provider/model delegate fields", async t => {
  const records = [
    {
      trace_id: "trace-flat-01",
      hop: "Cli",
      label: "git",
      args: "status --short --branch",
      duration_ms: 14,
      result: { exitCode: 128, stderr: "fatal: not a git repository" },
    },
    {
      trace_id: "trace-flat-01",
      hop: "Delegate",
      duration_ms: 95,
      provider: "agy",
      model: "gemini-4-neon",
      role: "implementation",
      task_title: "Polish web trace inspector rows",
    },
  ];
  const { root } = setup(t, async () => ({ records }));
  await tick();
  neutral(root);

  assert.equal(root.querySelector(".fw-trace-exit-badge").textContent, "exit 128");
  assert.equal(root.querySelector(".fw-trace-args-preview").textContent, "args: status --short --branch");
  assert.equal(root.querySelector(".fw-trace-stderr-body").textContent, "fatal: not a git repository");
  const del = root.querySelector(".fw-trace-delegate-preview");
  assert.equal(del.textContent, '→ agy/gemini-4-neon · role: implementation · "Polish web trace inspector rows"');
});

test("renders HTML and script payloads safely as text across stderr, thinking, args, and delegate fields", async t => {
  const xssThinking = `<svg onload=alert(1)><script>think()</script></svg> ${"safe-word ".repeat(35)}<b>tail</b>`;
  const traces = [{
    trace_id: "trace-xss-guard",
    spans: [
      { kind: "thinking", thinking: xssThinking },
      {
        hop: "delegate",
        tool_name: "<img src=x onerror=alert(2)>",
        delegate: {
          target: "<iframe src=javascript:alert(3)>",
          role: "<svg onload=alert(4)>",
          prompt: "<script>promptEvil()</script>",
          child_thread_id: "<object data=x>",
        },
        args: { "<script>": "<img src=x onerror=alert(5)>" },
        exit_code: 2,
        stderr: "<script>stderrEvil()</script>\n<img src=x onerror=alert(6)>",
      },
    ],
  }];
  const { root } = setup(t, async () => ({ traces }));
  await tick();

  const forbidden = "img,svg,script,iframe,object,embed,b";
  assert.equal(root.querySelector(forbidden), null);

  const thinkBtn = root.querySelector(".fw-trace-thinking-toggle");
  const stderrBtn = root.querySelector(".fw-trace-stderr-toggle");
  thinkBtn.click();
  stderrBtn.click();

  assert.equal(root.querySelector(forbidden), null);
  assert.ok(root.querySelector(".fw-trace-thinking-text").textContent.includes("<script>think()</script>"));
  assert.ok(root.querySelector(".fw-trace-thinking-text").textContent.includes("<b>tail</b>"));
  assert.ok(root.querySelector(".fw-trace-delegate-preview").textContent.includes("<iframe src=javascript:alert(3)>"));
  assert.ok(root.querySelector(".fw-trace-args-preview").textContent.includes('<script>="<img src=x onerror=alert(5)>"'));
  assert.ok(root.querySelector(".fw-trace-stderr-body").textContent.includes("<script>stderrEvil()</script>"));
  neutral(root);
});
