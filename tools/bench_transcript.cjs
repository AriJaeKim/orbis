// node tools/bench_transcript.cjs [iterations] [t3|native] [undated|dated] [full-base-sha]
// Synchronous DOM work only. JSDOM does not load subresources, decode images or paint.
const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const { createHash } = require("node:crypto");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const vm = require("node:vm");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const { dashboardPage } = require("../tests/support/web_page.cjs");

const root = join(__dirname, "..");
const [, , count = "3", source = "t3", timestamps = "undated", base = "4f7ac56c6ebb283f039f0564cddf2fdb49e44b8c"] = process.argv;
const iterations = Number(count);
assert.ok(process.argv.length <= 6 && ["t3", "native"].includes(source), "Expected t3 or native");
assert.ok(["dated", "undated"].includes(timestamps), "Expected dated or undated");
assert.match(base, /^[0-9a-f]{40}$/, "Expected a full base SHA");
assert.ok(Number.isSafeInteger(iterations) && iterations > 0, "Expected a positive iteration count");

function load(revision) {
  const read = path => revision
    ? execFileSync("git", ["--no-lazy-fetch", "show", revision + ":web/" + path],
      { cwd: root, encoding: "utf8", maxBuffer: 8 * 1024 * 1024 })
    : readFileSync(join(root, "web", path), "utf8");
  const html = dashboardPage(read);
  function section(from, to) {
    const start = html.indexOf(from), end = html.indexOf(to, start);
    assert.ok(start >= 0 && end > start, from);
    return html.slice(start, end);
  }
  // Match tests/thread_transcript.test.cjs and chat_thread_rows.cjs, whose helper
  // always reads the working asset. Keep every dependency on the measured revision.
  const source = [
    read("assets/chat_execution.js"), read("assets/thread_documents.js"), read("assets/thread_media.js"),
    read("assets/rich_text_markdown.js"), read("assets/thread_transcript.js"),
    section("function createChatEntry(", "function addEntry("),
    section("const FW_PROVIDER_LABELS =", "function getLiveRoutingTelemetry("),
    section("function getTraceIconMeta(", "function syncOrchWorkingBubble("),
    section("function addEntry(", "function setStatus(label, tone, model"),
    section("function esc(s) {", "function setDrawerOpen("),
    section("function fwThreadMessageKind(role)", "// Server state wins."),
    section("function t3WakeMarkup(", "async function refreshNativeT3("),
    section("function appendInlineRich(", "// 1. Compact Auto pill"),
    section("function renderConversation(", "window.__fwLoadChatThread ="),
  ].join("\n");
  return { revision: revision || "working tree", script: new vm.Script(source),
    sourceSha256: createHash("sha256").update(source).digest("hex"), samples: {} };
}

const imagePath = i => "C:/bench/frame-" + i + ".png";
const images = Array.from({ length: 100 }, (_, i) => ({
  message_id: "frame-" + i, role: "user", content: "![Frame " + i + "](" + imagePath(i) + ")",
  ...(timestamps === "dated" && { created_at: new Date(Date.UTC(2026, 11, 15, 10, i)).toISOString() }),
}));
const expected = images.map(m => m.created_at
  ? new Date(m.created_at).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" }) : undefined);

function measure({ script, samples }) {
  const dom = new JSDOM("<main></main>", { runScripts: "outside-only" });
  try {
    const ctx = dom.getInternalVMContext();
    const { document } = ctx;
    const stream = document.querySelector("main");
    const offline = () => assert.fail("Unexpected network request");
    Object.assign(ctx, { stream, orchStream: stream, streamEl: stream, isDockedOrch: false,
      titleEl: null, orchTitleEl: null, srcTagEl: null, isMainConsoleThread: () => false,
      isOrchVisible: () => false, ORCH_PAGE: { streamLimit: 160 }, MAIN_CONSOLE_TITLE: "Main",
      COPY_FEEDBACK_DURATION_MS: 1400, fetch: offline, XMLHttpRequest: offline, WebSocket: offline });
    script.runInContext(ctx);
    let created = 0;
    const create = document.createElement.bind(document);
    document.createElement = (name, ...args) => {
      if (name === "img") created++;
      return create(name, ...args);
    };
    let previous = new Set();
    function render(phase, thread, reply) {
      const tid = source === "t3" ? "t3:" + thread : thread;
      // A new snapshot per poll rules out accidental reuse by object identity.
      const rows = images.map(row => ({ ...row }));
      if (reply) rows.push({ message_id: "answer", role: "assistant", content: reply });
      ctx.__fwActiveChatThreadId = tid;
      created = 0;
      const start = performance.now();
      ctx.renderConversation(tid, {}, rows, [], source === "t3");
      const ms = performance.now() - start;

      const mounted = Array.from(stream.querySelectorAll("img"));
      assert.equal(mounted.length, images.length, phase);
      assert.equal(stream.childElementCount, rows.length, phase);
      Array.from(stream.children).forEach((row, i) => {
        assert.equal(row.dataset.replyThread, tid, phase);
        assert.equal(row.dataset.replyId, rows[i].message_id, phase);
        if (i < images.length) {
          assert.ok(row.contains(mounted[i]), phase);
          assert.equal(row.querySelector(".fw-md-ts")?.textContent, expected[i], phase);
          assert.equal(mounted[i].getAttribute("src"), "/v1/media/local?path=" + encodeURIComponent(imagePath(i)), phase);
        } else {
          assert.equal(row.querySelector(".fw-md").textContent.trim(), reply, phase);
        }
      });
      const retained = mounted.filter(img => previous.has(img)).length;
      (samples[phase] ??= []).push({ ms, created, retained });
      previous = new Set(mounted);
    }
    render("cold", "one");
    render("append", "one", "Review started");
    render("change", "one", "Review complete");
    render("same", "one", "Review complete");
    // Deliberately collide IDs and image content across threads.
    render("switch", "two", "Other thread");
  } finally {
    dom.window.close();
  }
}

const versions = [load(base), load(null)];
for (let i = 0; i < iterations; i++) {
  for (const version of i % 2 ? [...versions].reverse() : versions) measure(version);
}
for (const { revision, sourceSha256, samples } of versions) {
  const phases = {};
  for (const [phase, runs] of Object.entries(samples)) {
    const times = runs.map(r => r.ms).sort((a, b) => a - b);
    const percentile = p => +times[Math.ceil(p * times.length) - 1].toFixed(3);
    phases[phase] = { p50Ms: percentile(0.5), p95Ms: percentile(0.95),
      createdImgs: runs.map(r => r.created), retainedImgs: runs.map(r => r.retained) };
  }
  console.log(JSON.stringify({ revision, sourceSha256, source, timestamps, iterations, imageRows: images.length, phases }));
}
