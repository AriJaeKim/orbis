const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");

function section(first, last) {
  const start = html.indexOf(first), end = html.indexOf(last, start);
  assert.ok(start >= 0 && end > start);
  return html.slice(start, end);
}

const script = new vm.Script(section("const TRACE_TIMEOUT_MS =", "if (promptId && !window.FW_DEMO") +
  section("let activePromptAbort = null;", "const onboardingDraft ="));
const flush = () => new Promise(setImmediate);
const response = (status, body) => ({ status, ok: status < 400, json: async () => body });
const ack = () => response(202, { thread_id: "a", interrupt_requested: true });
function trace(status, extra) {
  return { prompt_id: "pa", found: true, events: [], next_index: 0, status,
    done: !["accepted", "running"].includes(status),
    turn: { thread_id: "a", prompt_id: "pa", status, ...extra } };
}

// Drive the actual composer, recovery loop and Stop handler with a manual poll clock.
async function start(interrupt = ack, accept = { thread_id: "a", prompt_id: "pa" }) {
  const turn = { threadId: "a", promptId: "pa", abortController: new AbortController() };
  const turns = new Map([["a", turn]]);
  const receipt = {}, nodes = {}, requests = [], toasts = [];
  const window = { __fwWorkingTurns: turns, __fwActiveChatThreadId: "a",
    get __fwWorkingTurn() { return turns.get(this.__fwActiveChatThreadId); },
    fwReplySettings: { projectFor() {}, notify() {} } };
  const h = { turn, turns, receipt, window, nodes, toasts, snap: trace("running"),
    posts: () => requests.filter(r => r.method === "POST"),
    async poll(snap) { h.snap = snap; h.tick(); await flush(); }
  };
  const ctx = vm.createContext({
    window, turn, threadId: "a", promptId: "pa", current: () => turns.get("a") === turn,
    AbortController, AbortSignal, state: { attachments: [] }, apiProfiles: new Map(),
    document: Object.assign(new EventTarget(), { documentElement: { getAttribute() {} } }),
    setTimeout(fn) { return h.tick = fn; }, clearTimeout(fn) { if (fn === h.tick) h.tick = null; },
    $: id => nodes[id] ??= { classList: { add() {}, remove() {} }, setAttribute() {} },
    resolveComposerSelection: () => ({ provider: "Auto", model: "Auto" }),
    getAskClarify() {}, getDelegationSummary() {}, openPromptConsoleForSubmission() {},
    showToast: message => toasts.push(message),
    async fetch(url, init) {
      requests.push({ url, ...init });
      if (url === "/v1/prompt") return response(202, { ok: true, accepted: true, ...accept });
      if (url === "/v1/prompt/trace?id=pa&after=0") return response(200, h.snap);
      if (url === "/v1/threads/a/interrupt") return interrupt();
      if (url === "/v1/threads/a") return response(200, { messages: h.snap.status === "completed"
        ? [{ role: "assistant", id: "r", content: "Answer" }] : [] });
      throw new Error("Unexpected URL " + url);
    }
  });
  script.runInContext(ctx);
  h.stop = () => assert.equal(ctx.stopActivePrompt(turn), true);
  h.result = ctx.submitComposer(undefined, { promptId: "pa", livePrompt: "Hello", targetThreadId: "a",
    skipNlRoute: true, skipEnsureThread: true, history: [], receipt });
  await flush();
  return h;
}

test("Stop pins the accepted turn across navigation and waits for terminal evidence", async () => {
  let finish;
  const h = await start(() => new Promise(resolve => { finish = resolve; }));
  assert.equal(JSON.parse(h.posts()[0].body).async, true);
  assert.equal(h.turn.accepted, true);
  h.stop();
  h.stop();
  const b = { threadId: "b", promptId: "pb", abortController: new AbortController() };
  h.turns.set("b", b);
  h.window.__fwActiveChatThreadId = "b";
  h.nodes.composerOutputBody.textContent = "B";
  await flush();
  assert.match(h.receipt.textContent, /Requesting stop/);
  assert.deepEqual(h.posts().map(r => r.url), ["/v1/prompt", "/v1/threads/a/interrupt"]);
  const request = h.posts()[1];
  assert.deepEqual(JSON.parse(request.body), { expected_prompt_id: "pa" });
  assert.equal(request.headers["Content-Type"], "application/json");
  assert.equal(request.credentials, "same-origin");
  assert.equal(request.redirect, "error");
  finish(ack());
  await flush();
  assert.match(h.receipt.textContent, /Waiting for confirmation/);
  assert.equal(h.turn.abortController.signal.aborted, false);
  h.stop();
  await h.poll(trace("interrupted", { error: "prompt_interrupted" }));
  assert.deepEqual({ ...await h.result }, { ok: false, aborted: true, error: "stopped" });
  assert.equal(h.turn.abortController.signal.aborted, false);
  assert.equal(h.posts().length, 2);
  assert.equal(b.abortController.signal.aborted, false);
  assert.equal(h.nodes.composerOutputBody.textContent, "B");
  assert.equal(h.toasts.some(message => /confirmation|stopped/i.test(message)), false);
});

for (const [name, fail] of [
  ["rejected", () => response(409, {})],
  ["offline", () => { throw new TypeError("network"); }],
  ["wrong thread", () => response(202, { thread_id: "b", interrupt_requested: true })],
  ["missing confirmation", () => response(202, { thread_id: "a" })]
]) test(name + " interrupt allows explicit Stop retry without resending the prompt", async () => {
  let attempts = 0;
  const h = await start(() => ++attempts === 1 ? fail() : ack());
  h.stop();
  await flush();
  assert.match(h.receipt.textContent, /Stop unconfirmed/);
  assert.equal(h.turn.abortController.signal.aborted, false);
  assert.equal(attempts, 1);
  h.stop();
  await flush();
  assert.equal(attempts, 2);
  await h.poll(trace("completed", { reply_id: "r" }));
  assert.equal((await h.result).reply, "Answer");
  assert.equal(h.posts().filter(r => r.url === "/v1/prompt").length, 1);
});

test("no thread interrupt for stale identities or a finished prompt", async () => {
  for (const snap of [trace("running", { prompt_id: "other" }), trace("running", { thread_id: "b" }),
    trace("completed", { reply_id: "r" })]) {
    const h = await start();
    h.snap = snap;
    h.stop();
    await flush();
    assert.equal(h.posts().length, 1);
    if (!snap.done) await h.poll(trace("completed", { reply_id: "r" }));
    assert.equal((await h.result).reply, "Answer");
  }
});

test("a replacement on the same thread during the trace check cannot be interrupted", async () => {
  const h = await start();
  h.stop();
  h.turns.set("a", { threadId: "a", promptId: "new", abortController: new AbortController() });
  await flush();
  assert.equal(h.posts().length, 1);
  assert.equal((await h.result).aborted, undefined);
});

test("a restart after a stop request is still reported as a restart", async () => {
  const h = await start();
  h.stop();
  await flush();
  await h.poll(trace("interrupted", { error: "daemon_restarted" }));
  const result = await h.result;
  assert.match(result.error, /restarted/);
  assert.equal(result.aborted, undefined);
  assert.doesNotMatch(h.nodes.composerOutputMeta.textContent, /Stopped/);
});

test("a late interrupt receipt cannot replace a completed reply", async () => {
  let finish;
  const h = await start(() => new Promise(resolve => { finish = resolve; }));
  h.stop();
  await flush();
  await h.poll(trace("completed", { reply_id: "r" }));
  assert.equal((await h.result).reply, "Answer");
  h.receipt.textContent = "Sent";
  finish(ack());
  await flush();
  assert.equal(h.receipt.textContent, "Sent");
  assert.equal(h.turn.requestInterrupt, undefined);
});

test("a mismatched acceptance never arms Stop for another prompt", async () => {
  const h = await start(ack, { thread_id: "a", prompt_id: "other" });
  assert.equal((await h.result).error, "Unexpected turn receipt");
  assert.equal(h.turn.requestInterrupt, undefined);
  assert.equal(h.posts().length, 1);
});
