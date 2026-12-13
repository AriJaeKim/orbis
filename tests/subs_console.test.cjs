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
