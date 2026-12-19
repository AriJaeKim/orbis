const test = require("node:test");
const assert = require("node:assert/strict");
const { getEventListeners } = require("node:events");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");
const start = html.indexOf("const TRACE_TIMEOUT_MS =", html.indexOf("const current = () => fwWorkingTurns.get(key) === turn"));
const end = html.indexOf("if (promptId && !window.FW_DEMO", start);
assert.ok(start > 0 && end > start);
const script = new vm.Script(html.slice(start, end));
const startedAt = 100000;
const user = { role: "user", content: "Hello" };
const answer = (offset = 0) => ({ role: "assistant", content: "Answer", id: "r",
  created_at: new Date(startedAt + offset).toISOString() });
const saved = { messages: [user, answer()] };
const expected = { ok: true, reply: "Answer", message_id: "r", thread_id: "a/b" };

function harness({ trace = { found: false }, thread = () => saved, hidden = false } = {}) {
  let now = startedAt;
  const document = Object.assign(new EventTarget(), { hidden });
  const controller = new AbortController();
  const turn = { startedAt, accepted: true, priorMessageCount: 0 };
  const requests = [];
  script.runInNewContext({
    turn, document, AbortController, AbortSignal, promptId: "p", threadId: "a/b", current: () => true,
    Date: class extends Date { static now() { return now; } },
    setTimeout(fn, ms) { return setImmediate(() => { now += ms; fn(); }); },
    clearTimeout: clearImmediate,
    async fetch(url, options) {
      requests.push([url, options.method || "GET"]);
      if (url === "/v1/prompt/trace?id=p&after=0") {
        return { ok: !!trace, json: async () => ({ prompt_id: "p", ...(trace?.found && { events: [], next_index: 0 }), ...trace }) };
      }
      return { ok: true, json: async () => thread(options.signal) };
    }
  });
  return {
    requests, document, controller, turn, elapsed: () => now - startedAt,
    recover: async () => ({ ...await turn.recoverReply("Hello", controller.signal) }),
    visibility(hidden, elapsed = 0) {
      now += elapsed;
      document.hidden = hidden;
      document.dispatchEvent(new Event("visibilitychange"));
    }
  };
}

test("an expired trace recovers a saved pair even with later messages, without resending", async () => {
  const h = harness({ thread: () => ({ thread: { messages: [...saved.messages, { role: "user", content: "Next" }] } }) });
  assert.deepEqual(await h.recover(), expected);
  assert.deepEqual(h.requests, [["/v1/prompt/trace?id=p&after=0", "GET"], ["/v1/threads/a%2Fb", "GET"]]);
});

test("a done trace accepts a reply three seconds behind the client clock", async () => {
  const h = harness({ trace: { found: true, done: true }, thread: () => ({ messages: [user, answer(-3000)] }) });
  assert.deepEqual(await h.recover(), expected);
});

test("recovery waits through a minute hidden and checks trace and thread on resume", async () => {
  const h = harness({ hidden: true, trace: null });
  const result = h.recover();
  await new Promise(setImmediate);
  assert.deepEqual(h.requests, []);
  h.visibility(false, 60000);
  assert.deepEqual(await result, expected);
  assert.deepEqual(h.requests, [["/v1/prompt/trace?id=p&after=0", "GET"], ["/v1/threads/a%2Fb", "GET"]]);
  assert.equal(getEventListeners(h.document, "visibilitychange").length, 0);
});

test("a full hide/show during a suspended retry still gets a fresh trace poll", async () => {
  const h = harness({ trace: null });
  const result = h.recover();
  await new Promise(setImmediate);
  h.visibility(true);
  h.visibility(false, 60000);
  assert.deepEqual(await result, expected);
  assert.equal(h.requests.filter(([url]) => url.startsWith("/v1/prompt/trace?")).length, 2);
});

test("resume grants a fresh disconnect interval if the daemon is still unreachable", async () => {
  let reads = 0;
  const h = harness({ hidden: true, trace: null, thread: () => ++reads === 1 ? null : saved });
  const result = h.recover();
  h.visibility(false, 90000);
  assert.deepEqual(await result, expected);
  assert.equal(h.requests.filter(([url]) => url.startsWith("/v1/prompt/trace?")).length, 30);
});

test("Stop releases a hidden recovery without reading or accepting a reply", async () => {
  const h = harness({ hidden: true });
  const result = h.recover();
  h.controller.abort();
  assert.equal((await result).ok, false);
  assert.deepEqual(h.requests, []);
  assert.equal(getEventListeners(h.document, "visibilitychange").length, 0);
});

test("a final read catches a late save after eviction or a trace outage", async () => {
  for (const trace of [{ found: false }, null]) {
    let reads = 0;
    const h = harness({ trace, thread: () => ++reads === 1 && trace ? {} : saved });
    assert.deepEqual(await h.recover(), expected);
    assert.equal(reads, trace ? 2 : 1);
  }
});

test("stale, unrelated and superseded replies cannot satisfy the prompt", async () => {
  for (const messages of [[user, answer(-15001)], [{ ...user, content: "Other" }, answer()],
    [user, answer(), user], [user, { ...user, content: "Other" }, answer()]]) {
    const h = harness({ thread: () => ({ messages }) });
    assert.match((await h.recover()).error, /Lost connection/);
  }
});
for (const stage of ["before trace", "after headers"]) {
  test("disconnect " + stage + " recovers by GET without a second POST", async () => {
    let posts = 0, reads = 0;
    const h = harness({ thread: () => ++reads === 1 ? { messages: [] } : saved });
    h.turn.accepted = false;
    const ctx = { ac: h.controller, liveTurn: Object.assign(h.turn, { threadId: "a/b", promptId: "p" }),
      activePromptId: "p", replyThreadId: "a/b", prompt: "Hello", submitOpts: { receipt: {} },
      post: async () => {
        posts++;
        if (stage === "before trace") throw new TypeError("offline");
        return { ok: true, json: async () => { throw new TypeError("body interrupted"); } };
      } };
    const begin = html.indexOf("const recover = async (err, accepted) =>");
    const send = html.slice(begin, html.indexOf("}, recover);", begin) + "}, recover);".length);
    const helpers = html.slice(html.indexOf("const THREAD_BUSY_RETRY_MS"), html.indexOf("const onboardingDraft ="));
    const result = await vm.runInNewContext(helpers + "(async () => {" + send + "return data; })()", ctx);
    assert.deepEqual({ ...result }, expected);
    assert.equal(posts, 1);
    assert.ok(h.requests.every(([, method]) => method === "GET"));
  });
}

test("an unaccepted repeat cannot claim the reply from five seconds ago", async () => {
  const messages = [user, answer(-5000)];
  const h = harness({ thread: () => ({ messages }) });
  h.turn.accepted = false;
  await h.turn.snapshotHistory();
  assert.match((await h.recover()).error, /Lost connection/);
  messages.push(user, { ...answer(), id: "new" });
  assert.equal((await h.recover()).message_id, "new");
});

for (const cancel of [false, true]) {
  test(cancel ? "cancel aborts the snapshot immediately" : "stalled history delays POST by at most 300 ms", async () => {
    const h = harness({ thread: signal => new Promise((_, reject) => {
      signal.throwIfAborted();
      signal.addEventListener("abort", () => reject(signal.reason), { once: true });
    }) });
    const begin = html.indexOf("if (replyThreadId && liveTurn?.threadId === replyThreadId && liveTurn.promptId === activePromptId) {", html.indexOf("turn.snapshotHistory ="));
    const end = html.indexOf("const { resp, data } = await sendThreadPrompt", begin);
    assert.ok(begin > 0 && end > begin);
    let posted = false;
    const submit = vm.runInNewContext('(async () => {' + html.slice(begin, end) + 'sendThreadPrompt(); })()', {
      replyThreadId: "a/b", activePromptId: "p", ac: h.controller,
      liveTurn: Object.assign(h.turn, { threadId: "a/b", promptId: "p" }),
      sendThreadPrompt() { posted = true; }
    });
    if (cancel) {
      h.controller.abort();
      await assert.rejects(submit, { name: "AbortError" });
      assert.equal(h.elapsed(), 0);
    } else {
      await submit;
      assert.equal(h.elapsed(), 300);
    }
    assert.equal(posted, !cancel);
    assert.equal(h.turn.priorMessageCount, undefined);
    assert.equal(getEventListeners(h.controller.signal, "abort").length, 0);
  });
}

test("202 waits for the saved reply without posting twice", async () => {
  const h = harness({ trace: { found: true, done: true, status: "completed",
    turn: { thread_id: "a/b", reply_id: "r" } } });
  h.turn.priorMessageCount = undefined;
  const source = html.slice(html.indexOf("const THREAD_BUSY_RETRY_MS"), html.indexOf("const onboardingDraft ="));
  const send = vm.runInNewContext(source + "\nsendThreadPrompt");
  let posts = 0;
  const result = await send(async () => {
    posts++;
    return { status: 202, ok: true, json: async () => ({
      ok: true, accepted: true, prompt_id: "p", thread_id: "a/b"
    }) };
  }, {}, h.controller, null, async (_, receipt) => {
    assert.equal(receipt.prompt_id, "p");
    return h.recover();
  });
  assert.equal(posts, 1);
  assert.deepEqual(result, expected);
  assert.equal(h.requests.length, 2);
});

test("restart interruption stops recovery immediately", async () => {
  const h = harness({ trace: { found: true, done: true, status: "interrupted", turn: { error: "daemon_restarted" } } });
  assert.match((await h.recover()).error, /restarted/);
  assert.equal(h.requests.length, 1);
});
