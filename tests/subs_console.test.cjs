const test = require("node:test");
const assert = require("node:assert/strict");
const html = require("./support/web_page.cjs").dashboardPage();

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
  const nodes = { fwSubsScrollTopBtn: top, fwScrollBottomBtn: bottom, chatsMessageStream: stream };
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
    ok: !failed || url !== "/v1/adhoc", status: 503,
    json: async () => url.includes("delegates") ? { delegates: [] } :
      { threads: url === "/v1/adhoc" ? [{ id: "adhoc_7", updated_at_ms: Date.now(), status: "completed", reply: "OK" }] : [] }
  });
  new Function("window", "document", "fetch", "loadThread", "streamEl", [
    'let orchThreadsLastActive, orchThreadsLastCount; const activeThreadId = "subs-console", isDockedOrch = false, allDelegates = [], DELEGATE_LIST_URL = "/v1/delegates?limit=100";',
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
    const activeThreadId = tid, restore = null, titleEl = null, orchTitleEl = null, srcTagEl = null;
    const ctrl = new AbortController();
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

for (const [state, label, tone] of [
  ["blocked", "Blocked", "danger"],
  ["no_change", "No change", "ok"],
]) {
  test("Thread Inspector and Subs treat " + state + " as finished", () => {
    function element() {
      return {
        children: [], setAttribute() {}, addEventListener() {},
        append(...nodes) { this.children.push(...nodes); },
        appendChild(node) { this.append(node); },
        replaceChildren(...nodes) { this.children = nodes; },
      };
    }
    const body = element();
    const inspector = new Function("document", "body", "window", [
      between("function classifySubStatus", "</script>"),
      between("let agentTimes = new Map()", "function renderRagHits"),
      between("function statusTone(st)", "function fmtTime(iso)"),
      between("function agentStatus(node)", "async function openThreadInFullChat("),
      `const filterBar = null, currentFilter = "completed";
       const agents = collectAgentRows([{ thread_id: "other", status: "working" }], [window.run]);
       renderTree();
       return { sub: classifySubStatus(window.run), tone: statusTone(window.run.state) };`,
    ].join("\n"))({ createElement: element }, body, { run: {
      id: "finished", parent_thread_id: "parent", provider: "codex", model: "gpt-6.3-astra",
      state, summary: "Final result", worktree: null,
      started_at: "2026-12-15T12:00:00+00:00", updated_at: "2026-12-15T12:01:05+00:00",
    } });
    assert.deepEqual(inspector.sub, { bucket: "done", label: state, tone });
    assert.equal(inspector.tone, tone);
    const rows = body.children[0].children;
    assert.equal(rows.length, 1);
    assert.equal(rows[0].className, "fw-agent-row fw-agent-row--" + state);
    const [header, , summary] = rows[0].children[0].children;
    assert.ok(header.children.find(el => el.className === "fw-agent-status").textContent.endsWith(label));
    assert.equal(header.children.find(el => el.className === "fw-agent-time").textContent, "1m 5s");
    assert.equal(summary.textContent, "Final result");
  });
}
test("bottom button follows docking with no optional Subs button", () => {
  const node = () => ({ addEventListener(name, handler) { this[name] = handler; },
    scrollHeight: 700, clientHeight: 200, scrollTop: 0 });
  let docked = false;
  const nodes = { orchPage: { classList: { contains: () => docked } },
    orchStream: node(), chatsMessageStream: node(), fwScrollBottomBtn: node() };
  const win = { ...node(), setTimeout(fn) { fn(); } };
  new Function("window", "document", between("function getActiveStream()", "if (document.readyState") + "initScrollBottom();")(
    win, { getElementById: id => nodes[id] });
  const click = () => nodes.fwScrollBottomBtn.click({ preventDefault() {} });
  click();
  assert.equal(nodes.chatsMessageStream.scrollTop, 700);
  assert.equal(nodes.orchStream.scrollTop, 0);
  assert.equal(nodes.fwScrollBottomBtn.hidden, true);
  docked = true;
  win.__fwSyncScrollBottomBtn();
  assert.equal(nodes.fwScrollBottomBtn.hidden, false);
  click();
  assert.equal(nodes.orchStream.scrollTop, 700);
});

test("concurrent Web stops retain independent errors and clear only the retried agent", async () => {
  const element = () => ({
    children: [], setAttribute() {}, addEventListener(type, fn) { this[type] = fn; },
    append(...nodes) { this.children.push(...nodes); }, appendChild(node) { this.append(node); },
    replaceChildren(...nodes) { this.children = nodes; }, querySelector() { return true; },
  });
  const body = element(), pending = [];
  new Function("document", "body", "window", "fetch", [
    between("let agentTimes = new Map()", "function renderRagHits"),
    between("function agentStatus(node)", "async function openThreadInFullChat("),
    `const filterBar = null, currentFilter = "all", dlg = { open: true };
     let inspectorVersion;
     const fwVisibleInterval = () => null, fwPanelReadsInvalidate = () => {};
     const agents = ["one", "two"].map(delegate_id => ({ delegate_id, status: "working" }));
     renderTree();`,
  ].join("\n"))({ createElement: element }, body, { confirm: () => true },
    () => new Promise(resolve => pending.push(resolve)));
  const stop = i => body.children.at(-1).children[i].children[1].click();
  const alerts = () => body.children.slice(0, -1).map(el => el.textContent);
  const first = stop(0), second = stop(1);
  pending[1]({ ok: false });
  await second;
  pending[0]({ ok: false });
  await first;
  assert.deepEqual(alerts(), ["two: Could not stop the agent. Try again.", "one: Could not stop the agent. Try again."]);
  const retry = stop(0);
  pending[2]({ ok: true, json: async () => ({ delegate: { id: "one", state: "cancelled" } }) });
  await retry;
  assert.deepEqual(alerts(), ["two: Could not stop the agent. Try again."]);
});

test("inspector redacts complete and truncated PGP private key blocks", () => {
  const redact = new Function(between("function redactAgentPreview(value)", "window.redactAgentPreview =") +
    "return redactAgentPreview;")();
  const key = "-----BEGIN PGP PRIVATE KEY BLOCK-----\nSYNTHETIC_PRIVATE_MATERIAL";
  assert.equal(redact(key), "[REDACTED]");
  assert.equal(redact(key + "\n-----END PGP PRIVATE KEY BLOCK-----\nafter"), "[REDACTED]\nafter");
});
