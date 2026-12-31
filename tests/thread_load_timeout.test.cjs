const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const path = require("node:path");

const html = require("./support/web_page.cjs").dashboardPage();

function section(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return html.slice(i, j);
}

function makeEl(tag = "div") {
  const el = {
    tagName: tag.toUpperCase(),
    className: "",
    textContent: "",
    dataset: {},
    style: {},
    attrs: {},
    children: [],
    listeners: {},
    disabled: false,
    setAttribute(k, v) { this.attrs[k] = v; },
    addEventListener(type, fn) { (this.listeners[type] ||= []).push(fn); },
    click() { for (const fn of this.listeners.click || []) fn(); },
    set innerHTML(v) { this._innerHTML = v; this.children = []; },
    get innerHTML() { return this._innerHTML || ""; },
    append(...nodes) { this.children.push(...nodes); },
    appendChild(node) { this.children.push(node); return node; },
    prepend(...nodes) { this.children.unshift(...nodes); },
    replaceChildren(...nodes) { this.children = [...nodes]; },
    remove() { this.removed = true; },
    querySelector(sel) {
      const cls = sel.startsWith(".") ? sel.slice(1) : null;
      for (const child of this.children) {
        if (!child || typeof child !== "object") continue;
        if (cls && String(child.className || "").split(/\s+/).includes(cls)) return child;
        const found = child.querySelector?.(sel);
        if (found) return found;
      }
      return null;
    },
  };
  return el;
}

function createHarness(fetchImpl, { allThreads = [] } = {}) {
  const stream = makeEl("div");
  const rendered = [];
  const window = { fwThreadTranscript: { captureOpen: () => () => {} }, __fwActiveChatThreadId: "main-console" };
  const ctx = vm.createContext({
    window,
    document: {
      createElement: makeEl,
      getElementById: () => null,
    },
    AbortController,
    setTimeout,
    clearTimeout,
    fetch: fetchImpl,
    MAIN_CONSOLE_ID: "main-console",
    MAIN_CONSOLE_TITLE: "Main Console",
    activeThreadId: "main-console",
    isDockedOrch: true,
    orchStream: stream,
    streamEl: stream,
    titleEl: { textContent: "" },
    orchTitleEl: { textContent: "" },
    srcTagEl: { textContent: "" },
    allThreads,
    archivedThreads: [],
    allSchedules: [],
    localThreadsCache: new Map(),
    setDrawerOpen() {},
    saveMainConsoleSnapshot() {},
    restoreMainConsoleView() {},
    renderThreadList() {},
    reattachWorkingTurn() {},
    openScheduleAsThread() {},
    T3_THREADS: "/threads",
    t3Request: fetchImpl,
    formatThreadSource: (t) => t.source || "Native",
    fwPickThreadMessages: (serverMsgs) => serverMsgs,
    fwSyncThreadCache: (cache, tid, msgs) => cache.set(String(tid), msgs),
    budgetConfirmedHistory() {},
    renderConversation(tid, thread, msgs, subagents, isT3, traces, expand, subMeta) {
      rendered.push({ tid, thread, msgs, subagents, traces, subMeta });
      stream.replaceChildren(...msgs.map((m) => Object.assign(makeEl("article"), { textContent: m.content })));
    },
    console,
  });
  const src = require("./chat_thread_selection.cjs")(html)
    + section("  function esc(s) {", "  function setDrawerOpen(open) {")
    + section("  let nativeT3 = null;", "  function t3WakeMarkup(")
    + section("  const activeChatStream =", "  const nativeDelegateRequests =")
    + section("  const T3_TRANSCRIPT_CACHE_LIMIT =", "  // Live delegate events")
    + section("  async function loadThread(", "  // Only local turns own a trace")
    + "\nthis.loadThread = loadThread;";
  vm.runInContext(src, ctx);
  return { ctx, stream, rendered };
}

test("loadThread sends bounded max_bytes query and AbortSignal", async () => {
  const calls = [];
  const { ctx, rendered } = createHarness(async (url, init) => {
    calls.push({ url, init });
    return {
      ok: true,
      json: async () => ({
        thread: { id: "thr_old", title: "Old chat", messages: [{ id: "m1", role: "assistant", content: "Hello" }] },
        has_more: false,
        older_cursor: null,
      }),
    };
  });
  await ctx.loadThread("thr_old");
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/v1/threads/thr_old?max_bytes=786432");
  assert.equal(calls[0].init.credentials, "same-origin");
  assert.ok(calls[0].init.signal instanceof AbortSignal);
  assert.equal(rendered.length, 1);
  assert.equal(rendered[0].msgs[0].content, "Hello");
});

test("hanging thread load times out via AbortController and Retry recovers", async () => {
  let attempt = 0;
  let abortedReason = null;
  const { ctx, stream, rendered } = createHarness((url, init) => {
    attempt += 1;
    if (attempt === 1) {
      return new Promise((_, reject) => {
        init.signal.addEventListener("abort", () => {
          abortedReason = init.signal.reason;
          const err = new Error("Aborted");
          err.name = "AbortError";
          reject(err);
        }, { once: true });
      });
    }
    return Promise.resolve({
      ok: true,
      json: async () => ({
        thread: { id: "thr_hang", title: "Older chat", messages: [{ id: "m2", role: "assistant", content: "Loaded!" }] },
        has_more: false,
        older_cursor: null,
      }),
    });
  }, { allThreads: [{ id: "thr_hang", title: "Older chat", snippet: "Cached preview" }] });

  await ctx.loadThread("thr_hang", null, null, { timeoutMs: 25 });
  assert.equal(abortedReason, "timeout");
  const errBox = stream.querySelector(".fw-thread-load-error");
  assert.ok(errBox, "renders error alert instead of staying stuck on Loading conversation...");
  assert.equal(errBox.attrs.role, "alert");
  assert.match(errBox.children[0].textContent, /Timed out loading conversation/);
  const retryBtn = stream.querySelector(".fw-thread-retry-btn");
  assert.ok(retryBtn, "renders Retry button even for known sidebar threads");

  retryBtn.click();
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(attempt, 2);
  assert.equal(stream.querySelector(".fw-thread-load-error"), null);
  assert.equal(rendered.length, 1);
  assert.equal(rendered[0].msgs[0].content, "Loaded!");
});

test("switching threads aborts the superseded in-flight request", async () => {
  const signals = {};
  let resolveSlow;
  const { ctx, rendered } = createHarness((url, init) => {
    if (url.includes("thr_slow")) {
      signals.slow = init.signal;
      return new Promise((resolve, reject) => {
        resolveSlow = resolve;
        init.signal.addEventListener("abort", () => reject(new Error("aborted")), { once: true });
      });
    }
    signals.fast = init.signal;
    return Promise.resolve({
      ok: true,
      json: async () => ({
        thread: { id: "thr_fast", title: "Fast", messages: [{ id: "f1", role: "user", content: "Fast msg" }] },
        has_more: false,
        older_cursor: null,
      }),
    });
  });

  const slowPromise = ctx.loadThread("thr_slow", null, null, { timeoutMs: 5000 });
  await ctx.loadThread("thr_fast", null, null, { timeoutMs: 5000 });
  await slowPromise;
  assert.equal(signals.slow.aborted, true);
  assert.equal(signals.slow.reason, "superseded");
  assert.equal(signals.fast.aborted, false);
  assert.equal(rendered.length, 1);
  assert.equal(rendered[0].tid, "thr_fast");
  assert.equal(typeof resolveSlow, "function");
});

test("bounded page with has_more renders Load older messages and prepends deduplicated history", async () => {
  const urls = [];
  const { ctx, stream, rendered } = createHarness(async (url) => {
    urls.push(url);
    if (!url.includes("cursor=")) {
      return {
        ok: true,
        json: async () => ({
          thread: { id: "thr_big", title: "Big", messages: [{ id: "m2", role: "assistant", content: "Newer" }] },
          has_more: true,
          older_cursor: "aabbcc",
        }),
      };
    }
    return {
      ok: true,
      json: async () => ({
        thread: {
          id: "thr_big",
          title: "Big",
          messages: [
            { id: "m1", role: "user", content: "Older" },
            { id: "m2", role: "assistant", content: "Newer" },
          ],
        },
        has_more: false,
        older_cursor: null,
      }),
    };
  });

  await ctx.loadThread("thr_big");
  const olderBtn = stream.querySelector(".fw-thread-older-btn");
  assert.ok(olderBtn, "shows Load older messages button when has_more is true");
  olderBtn.click();
  await new Promise((r) => setTimeout(r, 20));
  assert.deepEqual(urls, [
    "/v1/threads/thr_big?max_bytes=786432",
    "/v1/threads/thr_big?max_bytes=786432&cursor=aabbcc&include_delegates=0",
  ]);
  assert.equal(rendered.length, 2);
  assert.deepEqual(rendered[1].msgs.map((m) => m.id), ["m1", "m2"]);
  assert.equal(stream.querySelector(".fw-thread-older-btn"), null);
});

test("expired cursor (HTTP 409) on Load older messages refreshes latest page", async () => {
  const urls = [];
  let calls = 0;
  const { ctx, stream, rendered } = createHarness(async (url) => {
    urls.push(url);
    calls += 1;
    if (calls === 1) {
      return {
        ok: true,
        json: async () => ({
          thread: { id: "thr_exp", title: "Exp", messages: [{ id: "m2", role: "assistant", content: "V1" }] },
          has_more: true,
          older_cursor: "deadbeef",
        }),
      };
    }
    if (calls === 2) {
      return { ok: false, status: 409, json: async () => ({ error: "cursor_expired" }) };
    }
    return {
      ok: true,
      json: async () => ({
        thread: { id: "thr_exp", title: "Exp", messages: [{ id: "m3", role: "assistant", content: "Fresh" }] },
        has_more: false,
        older_cursor: null,
      }),
    };
  });

  await ctx.loadThread("thr_exp");
  stream.querySelector(".fw-thread-older-btn").click();
  await new Promise((r) => setTimeout(r, 20));
  assert.deepEqual(urls, [
    "/v1/threads/thr_exp?max_bytes=786432",
    "/v1/threads/thr_exp?max_bytes=786432&cursor=deadbeef&include_delegates=0",
    "/v1/threads/thr_exp?max_bytes=786432",
  ]);
  assert.equal(rendered.at(-1).msgs[0].content, "Fresh");
});

test("switching T3 and ad-hoc chats aborts each previous transcript fetch", async () => {
  const signals = [];
  const { ctx } = createHarness((url, init) => new Promise((_, reject) => {
    signals.push(init.signal);
    init.signal.addEventListener("abort", () => reject(new Error("aborted")));
  }));
  ctx.T3_THREADS = "/t3";
  vm.runInContext(section("  async function t3Request(", "  function t3List("), ctx);
  const first = ctx.loadThread("t3:a", null, { id: "a" });
  const second = ctx.loadThread("adhoc_b");
  assert.equal(signals[0].aborted, true);
  assert.equal(signals[1].aborted, false);
  ctx.clearThreadLoad();
  assert.equal(signals[1].aborted, true);
  await Promise.all([first, second]);
});

test("T3 first page shares pending work, expires and retries after failure", async () => {
  let now = 0, calls = 0;
  const ctx = vm.createContext({ T3_THREADS: "/t3", Date: { now: () => now },
    async t3Request() {
      if (++calls === 3) throw new Error("offline");
      return { threads: [] };
    } });
  vm.runInContext(section("  const T3_FIRST_PAGE_TTL_MS", "  let t3Pending;"), ctx);
  const first = ctx.t3ListPage();
  assert.equal(first, ctx.t3ListPage(0));
  assert.equal(first, ctx.t3ListPage(0, true));
  const page = await first;
  now = 2000;
  assert.equal(await ctx.t3ListPage(), page);
  await ctx.t3ListPage(20);
  assert.equal(calls, 2);
  now = 3000;
  await assert.rejects(ctx.t3ListPage(), /offline/);
  await ctx.t3ListPage();
  assert.equal(calls, 4);
  await ctx.t3ListPage(0, true);
  assert.equal(calls, 5);
});

test("T3 paints immediately, skips unchanged redraws and ignores late same-ID responses", async () => {
  const requests = [];
  const { ctx, stream, rendered } = createHarness(() => new Promise(resolve => requests.push(resolve)));
  const open = id => ctx.loadThread("t3:" + id, null, { id });
  const original = { messages: [{ content: "old" }], traces: [{ id: 1 }],
    subagents: [{ id: "child" }], subagents_total: 2, subagents_truncated: true };
  const first = open("a");
  assert.match(stream.textContent, /Loading T3/);
  requests.shift()(original);
  await first;
  const other = open("b");
  requests.shift()({ messages: [] });
  await other;
  stream.textContent = "";
  const late = open("a");
  assert.equal(stream.textContent, "");
  assert.deepEqual(rendered.at(-1), rendered[0]);
  const stale = requests.shift();
  const back = open("b");
  requests.shift()({ messages: [] });
  await back;
  const current = open("a");
  const count = rendered.length;
  stale({ messages: [{ content: "stale" }] });
  await late;
  requests.shift()(original);
  await current;
  assert.equal(rendered.length, count);
  const update = open("a");
  assert.equal(rendered.at(-1).msgs[0].content, "old");
  requests.shift()({ messages: [{ content: "new" }] });
  await update;
  assert.equal(rendered.at(-1).msgs[0].content, "new");
});

test("T3 list revalidates with its ETag and keeps the page after 304", async () => {
  let now = 0;
  const calls = [], replies = [[200, '"a"', { threads: [{ id: "1" }] }], [304, '"a"'], [500, '"bad"', { error: "offline" }], [304, '"a"']];
  const ctx = vm.createContext({ T3_THREADS: "/t3", Date: { now: () => now },
    async fetch(path, init) {
      calls.push([path, init.headers?.["If-None-Match"]]);
      const [status, tag, data] = replies.shift();
      return { status, ok: status === 200, headers: { get: () => tag }, json: async () => data };
    } });
  vm.runInContext(section("  async function t3Request(", "  function t3List(")
    + section("  const T3_FIRST_PAGE_TTL_MS", "  let t3Pending;"), ctx);
  const page = await ctx.t3ListPage();
  now = 3000;
  assert.equal(await ctx.t3ListPage(), page);
  now = 5000;
  assert.equal(await ctx.t3ListPage(), page);
  assert.equal(calls.length, 2, "a 304 starts a new shared interval");
  now = 6000;
  await assert.rejects(ctx.t3ListPage(), /offline/);
  assert.equal(await ctx.t3ListPage(), page);
  assert.deepEqual(calls, [["/t3?offset=0", undefined], ["/t3?offset=0", '"a"'], ["/t3?offset=0", '"a"'], ["/t3?offset=0", '"a"']],
    "a failed read must not replace the tag");
});

test("rapid T3 switches paint cached messages at once, abort old reads and ignore out-of-order answers", async () => {
  const requests = [];
  const { ctx, rendered } = createHarness((path, body, signal) =>
    new Promise(resolve => requests.push({ path, signal, resolve })));
  const open = id => ctx.loadThread("t3:" + id, null, { id });
  const answer = (request, content) => request.resolve({ messages: [{ content }] });
  for (const id of ["a", "b"]) {
    const opened = open(id);
    answer(requests.pop(), id + " cached");
    await opened;
  }
  const last = () => rendered.at(-1).msgs[0].content;
  const opens = [];
  for (const id of ["a", "b", "a"]) {
    opens.push(open(id));
    assert.equal(last(), id + " cached", "cached messages appear before any answer");
  }
  assert.deepEqual(requests.map(r => r.path.split("?")[0]), ["/threads/a", "/threads/b", "/threads/a"]);
  assert.deepEqual(requests.map(r => r.signal.aborted), [true, true, false]);
  answer(requests[2], "a new");
  await opens[2];
  const count = rendered.length;
  answer(requests[1], "b late");
  answer(requests[0], "a late");
  await Promise.all(opens);
  assert.equal(rendered.length, count);
  assert.equal(last(), "a new");
});

test("T3 evicts the least recently viewed thread after 16 entries", async () => {
  const { ctx, rendered } = createHarness(async () => ({ messages: [] }));
  const open = id => ctx.loadThread("t3:" + id, null, { id: String(id) });
  for (let i = 0; i < 16; i++) await open(i);
  await open(0);
  await open(16);
  const count = rendered.length;
  const hit = open(0);
  assert.equal(rendered.length, count + 1);
  await hit;
  const miss = open(1);
  assert.equal(rendered.length, count + 1);
  await miss;
  assert.equal(rendered.length, count + 2);
});

test("an older daemon can reject the opt-out without losing the cursor or the next page", async () => {
  const calls = [];
  const { ctx, stream, rendered } = createHarness(async (url, init) => {
    calls.push({ url, signal: init.signal });
    if (calls.length === 1) {
      return { ok: false, status: 400, json: async () => ({ error: { code: "unknown_query_parameter" } }) };
    }
    return { ok: true, json: async () => ({
      thread: { id: "thr_old", messages: [{ id: "m1", content: "Older" }] },
      has_more: true, older_cursor: "another",
    }) };
  });
  await ctx.loadThread("thr_old", null, null, {
    cursor: "abc+123", maxBytes: 4096, prependTo: [{ id: "m2", content: "Latest" }],
  });
  const path = "/v1/threads/thr_old?max_bytes=4096&cursor=abc%2B123";
  assert.deepEqual(calls.map(c => c.url), [path + "&include_delegates=0", path]);
  assert.equal(calls[0].signal, calls[1].signal);
  assert.deepEqual(rendered[0].msgs.map(m => m.id), ["m1", "m2"]);
  assert.ok(stream.querySelector(".fw-thread-older-btn"));
});

test("other cursor errors stay visible and do not trigger a legacy retry", async () => {
  const calls = [];
  const { ctx, stream, rendered } = createHarness(async url => {
    calls.push(url);
    return { ok: false, status: 400, json: async () => ({ error: { code: "invalid_thread_page_cursor" } }) };
  });
  await ctx.loadThread("thr_bad", null, null, { cursor: "bad" });
  assert.equal(calls.length, 1);
  assert.equal(rendered.length, 0);
  assert.match(stream.querySelector(".fw-thread-load-error").children[0].textContent, /HTTP 400/);
  assert.ok(stream.querySelector(".fw-thread-retry-btn"));
});

test("a superseded cursor read cannot retry when its legacy error body arrives late", async () => {
  const calls = [];
  const reading = Promise.withResolvers();
  const problem = Promise.withResolvers();
  const { ctx, rendered } = createHarness(async url => {
    calls.push(url);
    if (url.includes("cursor=")) {
      return { ok: false, status: 400, json() { reading.resolve(); return problem.promise; } };
    }
    return { ok: true, json: async () => ({ thread: { id: "b", messages: [] } }) };
  });
  const pending = ctx.loadThread("a", null, null, { cursor: "prev" });
  await reading.promise;
  await ctx.loadThread("b");
  problem.resolve({ error: { code: "unknown_query_parameter" } });
  await pending;
  assert.equal(calls.length, 2);
  assert.deepEqual(rendered.map(item => item.tid), ["b"]);
});

test("failed and superseded navigation restores the last loaded transcript and composer", async () => {
  const slow = Promise.withResolvers();
  const { ctx, stream } = createHarness(async url => {
    if (url.includes("good")) return { ok: true, json: async () => ({ messages: [{ content: "Keep me" }] }) };
    if (url.includes("slow")) return slow.promise;
    return { ok: false, status: 503 };
  }, { allThreads: [{ id: "good" }, { id: "broken" }] });
  const selected = [], targets = [];
  ctx.window.chatContext = { select: t => selected.push(t?.id), refresh() {} };
  ctx.window.__fwSyncComposerButtons = () => targets.push(ctx.window.__fwActiveChatThreadId);
  await ctx.loadThread("good");
  ctx.titleEl.textContent = "Previous chat";
  const message = stream.children[0];
  const pending = ctx.loadThread("slow");
  assert.equal(await ctx.loadThread("broken"), false);
  slow.resolve({ ok: false, status: 500 });
  await pending;
  assert.equal(ctx.activeThreadId, "good");
  assert.equal(ctx.titleEl.textContent, "Previous chat");
  assert.equal(targets.at(-1), "good");
  assert.equal(selected.at(-1), "good");
  assert.equal(stream.children.at(-1), message);
  assert.ok(stream.querySelector(".fw-thread-retry-btn"));
});
