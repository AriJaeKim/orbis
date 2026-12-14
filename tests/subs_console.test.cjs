const test = require("node:test");
const assert = require("node:assert/strict");
const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");

function between(start, end) {
  const from = html.indexOf(start);
  const to = html.indexOf(end, from);
  assert.ok(from >= 0 && to > from);
  return html.slice(from, to);
}

test("Subs unwraps results before clipping and skips telemetry without losing other text", () => {
  const preview = new Function(between("const SUBS_PREVIEW_CHARS", "</script>") + "return subsCardPreview;")();
  const telemetry = { duration_api_ms: 61815, stop_reason: "end_turn" };
  const summary = JSON.stringify({ ...telemetry, padding: "x".repeat(500), result: " Finished " });
  assert.equal(preview({ summary }), "Finished");
  assert.equal(preview({ summary: JSON.stringify(telemetry), output: "Report ready" }), "Report ready");
  assert.equal(preview({ summary: summary.slice(0, 100), task: "Review" }), "Review");
  assert.equal(preview({ snippet: '{"color":"blue"}' }), '{"color":"blue"}');
  assert.equal(preview({ output: "a".repeat(400) }).length, 280);
});

test("Subs scroll arrow follows the threshold and scrolls the active list smoothly to zero", () => {
  const element = () => ({ addEventListener(name, fn) { this[name] = fn; } });
  const top = element(), bottom = element();
  const stream = Object.assign(element(), { scrollHeight: 900, clientHeight: 300, scrollTop: 48,
    scrollTo(options) { this.options = options; } });
  const window = { ...element(), __fwActiveChatThreadId: "subs-console" };
  const nodes = { fwSubsScrollTopBtn: top, fwScrollBottomBtn: bottom, orchStream: stream };
  new Function("window", "document", between("(function initFwPolishBatch10Items()", "</script>"))(
    window, { getElementById: id => nodes[id] });
  assert.equal(top.hidden, true);
  stream.scrollTop++;
  stream.scroll();
  assert.equal(top.hidden, false);
  assert.equal(bottom.hidden, false);
  stream.scrollTop = 600;
  stream.scroll();
  assert.equal(bottom.hidden, true);
  top.click();
  assert.deepEqual(stream.options, { top: 0, behavior: "smooth" });
  window.__fwActiveChatThreadId = "other";
  stream.scroll();
  assert.equal(top.hidden, true);
});

test("all inline dashboard scripts parse", () => {
  const scripts = [...html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)];
  assert.ok(scripts.length > 10);
  for (const [, attrs, source] of scripts) {
    if (!/ld\+json|importmap/.test(attrs)) new Function(source);
  }
});

test("Subs refresh renders real Ad-Hoc cards, dispatches and clears stale failed reads", async () => {
  const window = {};
  const cards = [];
  const document = { createElement(tag) {
    const node = { dataset: {}, style: {}, append() {}, appendChild() {}, closest() {},
      setAttribute() {}, addEventListener(name, fn) { this[name] = fn; } };
    if (tag === "article") cards.push(node);
    return node;
  }};
  const stream = { querySelector() {}, replaceChildren(toggle) { this.firstElementChild = toggle; } };
  let opened, failed = false;
  const fetch = async url => ({
    ok: !failed || url !== "/api/adhoc", status: 503,
    json: async () => url.includes("delegates") ? { delegates: [] } :
      { threads: url === "/api/adhoc" ? [{ id: "adhoc_7", updated_at_ms: Date.now(), status: "completed", reply: "OK" }] : [] }
  });
  new Function("window", "document", "fetch", "loadThread", "streamEl", [
    'let orchThreadsLastActive, orchThreadsLastCount; const activeThreadId = "subs-console", isDockedOrch = false, allDelegates = [];',
    between("function classifySubStatus", "</script>"),
    between("function collectSubagentEntries", "function findSubagentById"),
    between("function renderSubsConsoleStream", "window.__fwRefreshSubsConsole ="),
    "window.render = () => renderSubsConsoleStream(streamEl);",
    between("async function fwTimedRequest", "function fwAfterPaint"),
    between("let stripRequest =", "const orchOpenBtn =")
  ].join("\n"))(window, document, fetch, id => opened = id, stream);
  await window.__fwFetchSubs();
  window.render();
  assert.equal(window.__fwOrchSubagents.recentFinishedCount, 1);
  cards[0].click();
  assert.equal(opened, "adhoc_7");
  failed = true;
  await window.__fwFetchSubs();
  window.render();
  assert.match(stream.textContent, /Ad-Hoc: HTTP 503/);
  assert.equal(window.__fwOrchSubagents.runningCount, null);
});

test("Ad-Hoc details never claim running without status and surface errors without falling through to saved threads", async () => {
  const open = new Function("fetch", "tsDirect", "document", "window", `return async tid => {
    const activeThreadId = tid, titleEl = null, orchTitleEl = null, srcTagEl = null;
    ${between("const adhocViewKey", "async function loadThread")}
    ${between("const adhocErrText", "function mergeAdhocThreads")}
    ${between('if (String(tid).startsWith("adhoc_"))', 'if (String(tid).startsWith("t3del_")')}
    throw Error("unexpected fallback");
  }`);
  const stream = { rows: [], dataset: {}, appendChild(row) { this.rows.push(row); }, replaceChildren(row) { this.error = row; }, set innerHTML(_) { this.rows = []; } };
  const doc = { createElement: () => ({ dataset: {}, append() {}, setAttribute() {} }) };
  await open(async () => ({ ok: true, json: async () => ({ thread: { id: "adhoc_1" } }) }), stream, doc, {})("adhoc_1");
  assert.equal(stream.rows.at(-1).dataset.streaming, "false");
  assert.notEqual(stream.rows.at(-1).dataset.rawMessage, "Running…");
  await open(async () => ({ status: 404, json: async () => null }), stream, doc, {})("adhoc_1");
  assert.match(stream.error.textContent, /HTTP 404/);
});
