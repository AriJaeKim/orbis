"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const ROOT = path.join(__dirname, "..");
const readWeb = (rel) => fs.readFileSync(path.join(ROOT, "web", rel), "utf8").replace(/\r\n/g, "\n");
const between = (src, start, end) => {
  const from = src.indexOf(start);
  assert.notEqual(from, -1, "missing start marker: " + start);
  const to = src.indexOf(end, from + start.length);
  assert.notEqual(to, -1, "missing end marker: " + end);
  return src.slice(from, to);
};

test("batched SSE trace frames ingest every event in sequence order instead of dropping tail items", () => {
  const bubbleSrc = readWeb("assets/bundles/dashboard/34-sync-orch-working-bubble.js");
  const msgSrc = readWeb("assets/bundles/dashboard/35-read-turn-messages.js");
  const acceptFn = between(bubbleSrc, "      let traceCursor = 0;", "      async function pollPromptTrace(");
  const sseBlock = between(
    msgSrc,
    '      if (promptId && !window.FW_DEMO && !window.fwDemoActive?.() && typeof window.EventSource === "function") {',
    "\n      let renderedTasks;"
  );

  const sources = [];
  class FakeEventSource {
    static CLOSED = 2;
    constructor(url) {
      this.url = url;
      this.readyState = 1;
      this.listeners = {};
      sources.push(this);
    }
    addEventListener(type, fn) { this.listeners[type] = fn; }
    close() { this.readyState = 2; }
    emit(type, data, lastEventId = "") {
      const ev = { type, data: typeof data === "string" ? data : JSON.stringify(data), lastEventId };
      if (type === "message" && this.onmessage) this.onmessage(ev);
      else if (this.listeners[type]) this.listeners[type](ev);
    }
  }

  const ingested = [];
  const turn = {};
  const cLiveStatus = { textContent: "" };
  const gemDot = { className: "" };
  const titleText = { textContent: "" };
  const latestWorkSnapshot = {};
  const ctx = vm.createContext({
    promptId: "p_batch_1",
    tracePath: "/v1/prompt/trace?id=p_batch_1",
    turn,
    cLiveStatus,
    gemDot,
    titleText,
    latestWorkSnapshot,
    current: () => true,
    ingestTraceEvent: (item) => ingested.push({ kind: item.kind, title: item.title }),
    window: { EventSource: FakeEventSource, fwChatViewport: { flush() {} } },
    JSON, Number, String, Array,
  });

  vm.runInContext(acceptFn + "\n" + sseBlock + "\nthis.__getCursor = () => traceCursor;", ctx);
  assert.equal(sources.length, 1);

  // Batch of 3 events in a single `trace` frame carrying final cursor `p_batch_1-3`.
  sources[0].emit("trace", {
    events: [
      { kind: "thinking", title: "Step 1" },
      { kind: "tool_call", title: "Step 2" },
      { kind: "tool_result", title: "Step 3" },
    ],
  }, "p_batch_1-3");

  assert.deepEqual(ingested.map((x) => x.title), ["Step 1", "Step 2", "Step 3"]);
  assert.equal(ctx.__getCursor(), 3);

  // Replay of already-seen sequence <= 3 is deduplicated; sequence 4 advances cleanly.
  sources[0].emit("trace", { events: [{ kind: "delta", title: "Replay 2" }] }, "p_batch_1-2");
  sources[0].emit("trace", { events: [{ kind: "delta", title: "Step 4" }] }, "p_batch_1-4");
  assert.deepEqual(ingested.map((x) => x.title), ["Step 1", "Step 2", "Step 3", "Step 4"]);
  assert.equal(ctx.__getCursor(), 4);
});

test("malformed or non-numeric SSE lastEventId suffixes never poison traceCursor", () => {
  const bubbleSrc = readWeb("assets/bundles/dashboard/34-sync-orch-working-bubble.js");
  const msgSrc = readWeb("assets/bundles/dashboard/35-read-turn-messages.js");
  const acceptFn = between(bubbleSrc, "      let traceCursor = 0;", "      async function pollPromptTrace(");
  const sseBlock = between(
    msgSrc,
    '      if (promptId && !window.FW_DEMO && !window.fwDemoActive?.() && typeof window.EventSource === "function") {',
    "\n      let renderedTasks;"
  );

  let es;
  class FakeEventSource {
    static CLOSED = 2;
    constructor() { this.readyState = 1; this.listeners = {}; es = this; }
    addEventListener(type, fn) { this.listeners[type] = fn; }
    close() { this.readyState = 2; }
  }

  const ingested = [];
  const ctx = vm.createContext({
    promptId: "p_mal_1",
    tracePath: "/v1/prompt/trace?id=p_mal_1",
    turn: {},
    cLiveStatus: { textContent: "" },
    gemDot: { className: "" },
    titleText: { textContent: "" },
    latestWorkSnapshot: {},
    current: () => true,
    ingestTraceEvent: (item) => ingested.push(item.title),
    window: { EventSource: FakeEventSource },
    JSON, Number, String, Array,
  });

  vm.runInContext(acceptFn + "\n" + sseBlock + "\nthis.__getCursor = () => traceCursor;", ctx);
  for (const badId of ["p-abc", "p--5", "p-1.5", "", "not_a_number"]) {
    es.listeners.trace({
      type: "trace",
      data: JSON.stringify({ kind: "status", title: "id:" + badId }),
      lastEventId: badId,
    });
  }
  es.listeners.trace({ type: "trace", data: "{truncated json", lastEventId: "p-1" });
  assert.equal(ctx.__getCursor(), 0);
  assert.equal(ingested.length, 5);

  es.listeners.trace({
    type: "trace",
    data: JSON.stringify({ kind: "status", title: "valid-seq" }),
    lastEventId: "p-2",
  });
  assert.equal(ctx.__getCursor(), 2);
  assert.equal(ingested.at(-1), "valid-seq");
});

test("orbis-trace-orbit _connectTraceSse unpacks array payloads and survives transient CONNECTING errors", () => {
  const modeSrc = readWeb("assets/bundles/orbis-trace-orbit/06-mode.js");
  const methodsSrc = "class Harness {\n" +
    between(modeSrc, "    async _pollAdhocEndpoint() {", "\n    /* ── Model Recomputation") +
    "\n}\nHarness;";

  const created = [];
  class FakeEventSource {
    static CONNECTING = 0;
    static OPEN = 1;
    static CLOSED = 2;
    constructor(url) {
      this.url = url;
      this.readyState = 1;
      this.listeners = {};
      this.closed = false;
      created.push(this);
    }
    addEventListener(type, fn) { this.listeners[type] = fn; }
    close() { this.closed = true; this.readyState = 2; }
  }

  const globalScope = { EventSource: FakeEventSource };
  const Harness = vm.runInNewContext(methodsSrc, { globalScope, JSON, Array, encodeURIComponent });
  const ingested = [];
  const updated = [];
  const inst = Object.assign(new Harness(), {
    destroyed: false,
    sseSource: null,
    ssePromptId: null,
    ingestEvent: (ev) => ingested.push(ev),
    updateTrace: (snap) => updated.push(snap),
  });

  // Pre-event error before any SSE payload arrives closes immediately.
  inst._connectTraceSse("p_pre");
  created[0].readyState = FakeEventSource.CONNECTING;
  created[0].onerror();
  assert.equal(created[0].closed, true);
  assert.equal(inst.sseSource, null);

  // Array payload unpacks individual object items, ignores primitives/nested arrays,
  // and keeps the socket alive across transient CONNECTING errors until CLOSED.
  inst._connectTraceSse("p_live");
  const es = created[1];
  es.listeners.trace({ data: JSON.stringify([{ kind: "thinking" }, null, "bad", [1], { kind: "tool_call" }]) });
  assert.deepEqual(ingested, [{ kind: "thinking" }, { kind: "tool_call" }]);

  es.readyState = FakeEventSource.CONNECTING;
  es.onerror();
  assert.equal(es.closed, false);
  assert.equal(inst.sseSource, es);

  es.readyState = FakeEventSource.CLOSED;
  es.onerror();
  assert.equal(es.closed, true);
  assert.equal(inst.sseSource, null);
});

test("orbis-trace-orbit _pollAdhocEndpoint drops stale responses resolved after destroy()", async () => {
  const modeSrc = readWeb("assets/bundles/orbis-trace-orbit/06-mode.js");
  const methodsSrc = "class Harness {\n" +
    between(modeSrc, "    async _pollAdhocEndpoint() {", "\n    _connectTraceSse(") +
    "\n}\nHarness;";

  let resolveFetch;
  const globalScope = {
    fetch: () => new Promise((resolve) => { resolveFetch = resolve; }),
  };
  const Harness = vm.runInNewContext(methodsSrc, { globalScope, Array });
  let recomputes = 0;
  const inst = Object.assign(new Harness(), {
    destroyed: false,
    adhocThreadsCache: [],
    _recomputeModel: () => { recomputes++; },
  });

  const pending = inst._pollAdhocEndpoint();
  inst.destroyed = true;
  resolveFetch({ ok: true, json: async () => ({ threads: [{ id: "ah_1" }] }) });
  await pending;
  assert.equal(recomputes, 0);
  assert.deepEqual(inst.adhocThreadsCache, []);
});

test("FWOperatorPanel.request fails closed on top-level JSON array or non-object responses", async () => {
  const src = readWeb("assets/operator_panel.js");
  let replyBody = [];
  const win = {
    fetch: async () => ({ ok: true, status: 200, json: async () => replyBody }),
    document: { getElementById: () => null, addEventListener() {} },
  };
  vm.runInNewContext(src, { window: win, document: win.document, Set, Map, Error, String, JSON });

  await assert.rejects(() => win.FWOperatorPanel.request("/v1/prs"), /Invalid daemon response/);
  replyBody = "plain-string";
  await assert.rejects(() => win.FWOperatorPanel.request("/v1/prs"), /Invalid daemon response/);
  replyBody = { ok: true, watches: [] };
  assert.deepEqual(await win.FWOperatorPanel.request("/v1/prs"), { ok: true, watches: [] });
});

test("turn_events_panel refuses stalled has_more pages and refreshes settlement on active thread filter", async () => {
  const src = readWeb("assets/turn_events_panel.js")
    .replace('import("./generated/v1-routes.js")', "Promise.resolve(routes)");
  const el = (tag, text) => {
    const self = {
      tag, textContent: text ?? "", children: [], listeners: {}, parent: null,
      append(...items) { items.forEach((it) => { if (typeof it === "object") it.parent = self; self.children.push(it); }); },
      remove() { self.parent.children.splice(self.parent.children.indexOf(self), 1); },
      replaceChildren() { self.children.length = 0; },
      addEventListener(type, fn) { self.listeners[type] = fn; },
    };
    return self;
  };
  let setup;
  let settlementState = "waiting_for_input";
  let eventsReply = { events: [], next_after_seq: 4, has_more: false };
  const calls = [];
  const run = async (fn) => fn();
  const win = {
    FWOperatorPanel: {
      el,
      button: (lbl, fn) => Object.assign(el("button", lbl), { click: fn }),
      request: async (url) => {
        calls.push(url);
        if (url.startsWith("/v1/turns/settlement")) {
          return { state: settlementState, dependencies: [], waiting_runtime_requests: ["req_1"], truncated: false };
        }
        return eventsReply;
      },
      mount: (_id, fn) => { setup = fn; },
    },
  };
  const content = el("div");
  vm.runInNewContext(src, {
    window: win, Number, Array, Error, String,
    routes: { V1_ROUTES: { getTurnsEvents: "/v1/turns/events", getTurnsSettlement: "/v1/turns/settlement" } },
  });
  const refresh = await setup(content, run);
  const [form, settlement, , , next] = content.children;
  const input = form.children[0].children[0];

  // Apply filter: loads both settlement and page 1 (cursor -> 4).
  let lastRun;
  win.FWOperatorPanel.button = (lbl, fn) => Object.assign(el("button", lbl), { click: fn });
  input.value = "thr_live";
  form.listeners.submit({ preventDefault() {} });
  await new Promise((resolve) => setImmediate(resolve));
  assert.match(settlement.textContent, /Waiting for input/);

  // Periodic/manual refresh re-queries settlement for the active thread filter.
  settlementState = "settled";
  await refresh();
  assert.match(settlement.textContent, /Settled/);

  // A page claiming has_more: true without advancing next_after_seq past cursor (4) fails closed.
  eventsReply = { events: [], next_after_seq: 4, has_more: true };
  await assert.rejects(async () => {
    lastRun = next.click();
    await lastRun;
  }, /Invalid turn event page/);
});

test("simpleFleetRunningMount escapes untrusted gate_queue PR identifiers and summary text", () => {
  const src = readWeb("assets/bundles/dashboard/18-render-pipeline.js");
  const renderFn = between(src, "  function renderPipeline() {", "\n  const SAFETY_TO_HOOK_KEY =");
  const escapeHtml = (s) => String(s ?? "")
    .replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;").replace(/'/g, "&#39;");

  const simpleRun = { innerHTML: "" };
  const els = { simpleFleetRunningMount: simpleRun };
  const liveData = {
    open_prs: { ok: true, count: 1, items: [{ number: 12, title: "ok" }] },
    gate_queue: {
      available: true,
      running: [{ pr: '<img src=x onerror="alert(1)">', head_short: '"><script>evil()</script>', elapsed_s: 45 }],
      queued: [{ pr: '<svg onload="alert(2)">' }, { pr: "42" }],
      recent_completed: [{ pr: "<b>9</b>", state: "passed", ran: 10, failed: 0, finished_at: "2027-01-01T00:00:00Z" }],
    },
  };
  const ctx = vm.createContext({
    $: (id) => els[id] || null,
    document: { createElement: () => ({ style: {}, setAttribute() {}, appendChild() {}, append() {} }) },
    liveData,
    state: { loops: [] },
    escapeHtml,
    safeHttpUrl: () => "#",
    openPrView: () => ({ visible: [], summary: '<script>alert("sum")</script>' }),
    fwNormalizeWorktrees: () => ({ items: [] }),
    worktreeCountLabel: () => "0",
    fwNormalizeCollab: () => ({ items: [], count: 0 }),
    fmtClockShort: () => "12:00",
    fmtDurShort: () => "45s",
    String, Array, Boolean, Math,
  });

  vm.runInContext(renderFn + "\nrenderPipeline();", ctx);
  assert.doesNotMatch(simpleRun.innerHTML, /<script|<img|<svg|<b>9<\/b>/i);
  assert.match(simpleRun.innerHTML, /&lt;svg onload=&quot;alert\(2\)&quot;&gt;/);
  assert.match(simpleRun.innerHTML, /&lt;script&gt;alert\(&quot;sum&quot;\)&lt;\/script&gt;/);
});

test("t3-markdown-renderer escapes URLs with apostrophes and ampersands once without double-escaping", () => {
  const mdSrc = readWeb("assets/bundles/t3-markdown-renderer.js");
  const seenDocs = [];
  const seenT3 = [];
  const ctx = vm.createContext({
    window: {
      __fwIsSafeMediaUrl: (u) => u.startsWith("https://"),
      fwThreadMedia: {
        isT3Attachment: (u) => {
          seenT3.push(u);
          return u.startsWith("/api/t3/attachments/");
        },
        parseDocument: (u) => {
          seenDocs.push(u);
          return /\.md$/i.test(u) ? { path: u } : null;
        },
      },
    },
  });
  vm.runInContext(mdSrc, ctx);
  const render = ctx.window.renderFwMarkdown;

  const imgHtml = render("![Chart](https://example.com/a'b&c=1.png)");
  assert.match(imgHtml, /data-path="https:\/\/example\.com\/a&#39;b&amp;c=1\.png"/);
  assert.doesNotMatch(imgHtml, /&amp;amp;|&amp;#39;/);

  const t3Html = render("[Shot](/api/t3/attachments/att_1?token=a&owner=o'neil)");
  assert.equal(seenT3[0], "/api/t3/attachments/att_1?token=a&owner=o'neil");
  assert.match(t3Html, /data-path="\/api\/t3\/attachments\/att_1\?token=a&amp;owner=o&#39;neil"/);
  assert.doesNotMatch(t3Html, /&amp;amp;|&amp;#39;/);

  const docHtml = render("[Notes](docs/user's-guide&notes.md)");
  assert.equal(seenDocs.at(-1), "docs/user's-guide&notes.md");
  assert.match(docHtml, /data-fw-doc="docs\/user&#39;s-guide&amp;notes\.md"/);
  assert.doesNotMatch(docHtml, /&amp;amp;|&amp;#39;/);
});

test("t3-markdown-renderer blocks XSS attribute breakout across links, file titles, and unsafe schemes", () => {
  const mdSrc = readWeb("assets/bundles/t3-markdown-renderer.js");
  const ctx = vm.createContext({ window: { __fwIsSafeMediaUrl: () => false } });
  vm.runInContext(mdSrc, ctx);
  const render = ctx.window.renderFwMarkdown;

  const xssLink = render('[Click](javascript:foo) [File](file:///tmp/a"onmouseover="x)');
  assert.doesNotMatch(xssLink, /javascript:|<a\b|onmouseover="/i);
  assert.match(xssLink, /title="file:\/\/\/tmp\/a&quot;onmouseover=&quot;x"/);
});

test("saved themes sanitize swatch CSS injection and allow keyboard Delete without activating theme", () => {
  const settingsSrc = readWeb("assets/bundles/dashboard/48-open-settings.js");
  const slice = between(
    settingsSrc,
    "    // Saved Custom Themes (localStorage)",
    "\n    // Opt-In Companion Widget controls"
  );
  const escapeHtml = (s) => String(s ?? "")
    .replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;").replace(/'/g, "&#39;");

  const storage = new Map([
    ["fw_saved_themes_v1", JSON.stringify([{
      name: "Injected",
      bg: "#112233;position:fixed;inset:0",
      card: "rgb(10, 20, 30)",
      accent: "url(javascript:alert(1))",
      orbAccent: "#445566",
    }])],
  ]);

  let deleteBtns = [];
  let cards = [];
  const grid = {
    _html: "",
    set innerHTML(val) {
      this._html = val;
      deleteBtns = [];
      cards = [];
      if (!val.includes("data-saved-theme-idx")) return;
      const delBtn = {
        listeners: {},
        getAttribute: (k) => (k === "data-delete-saved-theme" ? "0" : null),
        hasAttribute: (k) => k === "data-delete-saved-theme",
        closest: (sel) => (sel === "[data-delete-saved-theme]" ? delBtn : null),
        addEventListener(type, fn) { this.listeners[type] = fn; },
      };
      const card = {
        listeners: {},
        getAttribute: (k) => (k === "data-saved-theme-idx" ? "0" : null),
        hasAttribute: (k) => k === "data-saved-theme-idx",
        closest: () => null,
        addEventListener(type, fn) { this.listeners[type] = fn; },
      };
      deleteBtns.push(delBtn);
      cards.push(card);
    },
    get innerHTML() { return this._html; },
    querySelectorAll(sel) {
      if (sel === "[data-delete-saved-theme]") return deleteBtns;
      if (sel === "[data-saved-theme-idx]") return cards;
      return [];
    },
  };

  let applied = 0;
  const ctx = vm.createContext({
    $: (id) => (id === "settingsSavedThemesGrid" ? grid : null),
    window: {
      localStorage: {
        getItem: (k) => storage.get(k) ?? null,
        setItem: (k, v) => storage.set(k, v),
      },
    },
    state: { theme: "obsidian" },
    getActiveResolvedTheme: () => ({ label: "Obsidian", bg: "#000", card: "#111", ink: "#fff", accent: "#0af" }),
    applyTheme: () => { applied++; },
    showToast() {},
    escapeHtml,
    JSON, Array, Number, String,
  });

  vm.runInContext(slice, ctx);
  assert.doesNotMatch(grid.innerHTML, /position:fixed|javascript:/i);
  assert.match(grid.innerHTML, /background:#080A0E/);
  assert.match(grid.innerHTML, /background:rgb\(10, 20, 30\)/);
  assert.match(grid.innerHTML, /background:#7DC9FC/);
  assert.match(grid.innerHTML, /background:#445566/);
  assert.match(grid.innerHTML, /role="group"/);

  // Pressing Enter or Space while focused on the nested Delete button must NOT trigger card activation.
  let defaultPrevented = false;
  cards[0].listeners.keydown({
    key: "Enter",
    target: deleteBtns[0],
    preventDefault() { defaultPrevented = true; },
  });
  assert.equal(defaultPrevented, false);
  assert.equal(applied, 0);

  // Pressing Enter on the card itself activates the saved theme.
  cards[0].listeners.keydown({
    key: "Enter",
    target: cards[0],
    preventDefault() { defaultPrevented = true; },
  });
  assert.equal(defaultPrevented, true);
  assert.equal(applied, 1);
});

test("global g navigation chords work when idle and are suppressed by open modals, IME, and editables", () => {
  const src = readWeb("assets/bundles/console-polish/13-fetch-threads.js");
  const chordSrc = between(src, "  // Keyboard `g` chords", "\n  const CHATS_THREADS_POLL_MS =");

  let keyHandler;
  let modalMatch = null;
  const switched = [];
  const ctx = vm.createContext({
    document: {
      addEventListener: (type, fn) => { if (type === "keydown") keyHandler = fn; },
      querySelector: () => modalMatch,
    },
    window: { switchTab: (tab) => switched.push(tab) },
    setTimeout: () => 1,
    clearTimeout() {},
    String, Boolean,
  });
  vm.runInContext(chordSrc, ctx);

  const fire = (key, overrides = {}) => {
    let prevented = false;
    keyHandler({
      key,
      target: { tagName: "DIV", isContentEditable: false, closest: () => null },
      defaultPrevented: false,
      isComposing: false,
      keyCode: 0,
      metaKey: false, ctrlKey: false, altKey: false, shiftKey: false,
      preventDefault() { prevented = true; },
      ...overrides,
    });
    return prevented;
  };

  // Normal idle `g c` and `g p` chords navigate cleanly.
  assert.equal(fire("g"), false);
  assert.equal(fire("c"), true);
  assert.equal(fire("g"), false);
  assert.equal(fire("p"), true);
  assert.deepEqual(switched, ["chats", "project"]);

  // Open modal cancels a pending `g` chord and blocks new chords.
  fire("g");
  modalMatch = { id: "settingsBackdrop" };
  assert.equal(fire("f"), false);
  modalMatch = null;
  assert.equal(fire("f"), false, "pending g must have been cleared when modal intercepted");
  assert.deepEqual(switched, ["chats", "project"]);
});

test("global g navigation chords ignore IME composition, defaultPrevented, Shift, and contenteditable descendants", () => {
  const src = readWeb("assets/bundles/console-polish/13-fetch-threads.js");
  const chordSrc = between(src, "  // Keyboard `g` chords", "\n  const CHATS_THREADS_POLL_MS =");

  let keyHandler;
  const switched = [];
  vm.runInNewContext(chordSrc, {
    document: {
      addEventListener: (type, fn) => { if (type === "keydown") keyHandler = fn; },
      querySelector: () => null,
    },
    window: { switchTab: (tab) => switched.push(tab) },
    setTimeout: () => 1,
    clearTimeout() {},
    String, Boolean,
  });

  const base = (key, extra = {}) => ({
    key,
    target: { tagName: "SPAN", isContentEditable: false, closest: () => null },
    defaultPrevented: false,
    isComposing: false,
    keyCode: 0,
    metaKey: false, ctrlKey: false, altKey: false, shiftKey: false,
    preventDefault() {},
    ...extra,
  });

  // IME composition (isComposing / 229) and defaultPrevented are ignored.
  keyHandler(base("g", { isComposing: true }));
  keyHandler(base("c"));
  keyHandler(base("g", { keyCode: 229 }));
  keyHandler(base("c"));
  keyHandler(base("g", { defaultPrevented: true }));
  keyHandler(base("c"));

  // Shift+G or nested contenteditable resets pending chord instead of firing.
  keyHandler(base("g"));
  keyHandler(base("C", { shiftKey: true }));
  keyHandler(base("g"));
  keyHandler(base("o", {
    target: { tagName: "SPAN", isContentEditable: false, closest: (sel) => (sel === '[contenteditable="true"]' ? {} : null) },
  }));
  assert.deepEqual(switched, []);
});
