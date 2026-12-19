const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");

function section(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, `section not found: ${start} -> ${end}`);
  return html.slice(i, j);
}

class FakeElement {
  constructor(tag) {
    this.tagName = String(tag || "div").toUpperCase();
    this.id = "";
    this.className = "";
    this.style = {};
    this.dataset = {};
    this.attrs = {};
    this.children = [];
    this.parentNode = null;
    this.listeners = {};
    this.textContent = "";
    this.hidden = false;
  }
  setAttribute(k, v) {
    this.attrs[k] = String(v);
    if (k === "id") this.id = String(v);
  }
  getAttribute(k) { return this.attrs[k] ?? null; }
  addEventListener(type, fn) {
    (this.listeners[type] ||= []).push(fn);
  }
  click() {
    for (const fn of this.listeners.click || []) fn({ preventDefault() {} });
  }
  appendChild(child) {
    if (!child) return child;
    if (child.parentNode) child.parentNode.removeChild(child);
    child.parentNode = this;
    this.children.push(child);
    return child;
  }
  append(...nodes) {
    for (const n of nodes) this.appendChild(n);
  }
  insertBefore(child, ref) {
    if (!child) return child;
    if (child.parentNode) child.parentNode.removeChild(child);
    const idx = this.children.indexOf(ref);
    child.parentNode = this;
    if (idx >= 0) this.children.splice(idx, 0, child);
    else this.children.push(child);
    return child;
  }
  removeChild(child) {
    const idx = this.children.indexOf(child);
    if (idx >= 0) {
      this.children.splice(idx, 1);
      child.parentNode = null;
    }
  }
  remove() {
    if (this.parentNode) this.parentNode.removeChild(this);
  }
  replaceChildren(...nodes) {
    for (const c of this.children) c.parentNode = null;
    this.children = [];
    this.append(...nodes);
  }
  _matches(sel) {
    if (sel.startsWith("#")) return this.id === sel.slice(1);
    const attrMatch = sel.match(/\[data-side-chat-id="([^"]+)"\]/);
    if (attrMatch) {
      const wantId = attrMatch[1].replace(/\\(["\\])/g, "$1");
      if (this.dataset.sideChatId !== wantId) return false;
      const clsPart = sel.slice(0, sel.indexOf("["));
      return clsPart.split(".").filter(Boolean).every((c) => this.className.split(/\s+/).includes(c));
    }
    if (sel.startsWith(".")) {
      return sel.split(".").filter(Boolean).every((c) => this.className.split(/\s+/).includes(c));
    }
    return false;
  }
  querySelectorAll(sel) {
    const out = [];
    const walk = (node) => {
      for (const c of node.children) {
        if (c._matches(sel)) out.push(c);
        walk(c);
      }
    };
    walk(this);
    return out;
  }
  querySelector(sel) {
    return this.querySelectorAll(sel)[0] || null;
  }
  get lastChild() {
    return this.children[this.children.length - 1] || null;
  }
}

function setupHarness() {
  const stream = new FakeElement("div");
  const loaded = [];
  const toasts = [];
  const storage = new Map();
  const window = {
    innerWidth: 1280,
    __fwActiveChatThreadId: "main-console",
    __fwOrchPromptActive: false,
    __fwAllAdhocThreads: [],
    liveData: {},
    showToast: (m) => toasts.push(m),
    __fwSideChat: {
      routeNote: () => true
    },
    __fwMainConsoleRoute: {
      get: () => "auto_side_chat",
      stayInConsole: () => true,
      matchThread: (_p, threads) => threads.find((t) => t.thread_id === "sky") || null
    }
  };
  const ctx = vm.createContext({
    window,
    document: {
      createElement: (tag) => new FakeElement(tag),
      getElementById: () => null
    },
    localStorage: {
      getItem: (k) => storage.get(k) ?? null,
      setItem: (k, v) => storage.set(k, v)
    },
    MAIN_CONSOLE_ID: "main-console",
    activeThreadId: "main-console",
    isDockedOrch: true,
    orchStream: stream,
    streamEl: stream,
    orchTitleEl: null,
    titleEl: null,
    srcTagEl: null,
    allThreads: [{ thread_id: "sky", id: "sky", title: "Ocean shaders", status: "idle" }],
    allDelegates: [],
    allSchedules: [],
    localThreadsCache: new Map(),
    withMainConsole: (rows) => rows,
    renderThreadList: () => {},
    renderSideChatsBar: () => {},
    collectSubagentEntries: () => [],
    collectOrchestratorOutputItems: () => [],
    buildDelegateItem: (d) => d,
    scheduleActivity: () => null,
    appendWorkClock: () => {},
    fwPanelReadsInvalidate: () => {},
    bareSubagentId: (id) => String(id || "").replace(/^(?:t3:|delegate:)/, ""),
    normStatus: (obj) => String((obj && (obj.status || obj.state)) || "").trim().toLowerCase(),
    isRunningStatus: (st) => ["running", "working", "active", "in_progress", "queued"].includes(String(st || "").toLowerCase()),
    formatThreadSource: (t) => String((t && t.source) || "Native"),
    loadThread: (id) => { loaded.push(id); },
    fetch: async () => ({
      ok: true,
      json: async () => ({ thread: { id: "thr_side_1", title: "Fix shaders", status: "running" } })
    })
  });

  const code = [
    section("  const optimisticSideChats = new Map();", "  function collectCompletedItems("),
    section("  const ORCH_OUTPUTS_COLLAPSED_KEY =", "    if (orchItems.length) {") + "\n    box.appendChild(summary);\n    if (!existing) ts.appendChild(box);\n  }\n",
    require("./chat_thread_selection.cjs")(html),
    section("  async function ensureConversationThread(", "  window.__fwEnsureConversationThread =")
  ].join("\n");

  vm.runInContext(code, ctx);
  return { ctx, window, stream, loaded, toasts };
}

test("side chat creation shows immediately in Running now and as a clickable message bubble, without duplicates after live sync", async () => {
  const { ctx, window, stream, loaded } = setupHarness();

  // 1. Trigger side chat creation (auto_side_chat + stay in console) before any poll/SSE tick
  const res = await ctx.ensureConversationThread("Ocean shaders follow-up", null, null, false);
  assert.equal(res.routedToSideChat, true);
  assert.equal(res.stayedInConsole, true);

  // Immediately visible in "Running now"
  const runRows = stream.querySelectorAll(".orch-feed-run");
  assert.equal(runRows.length, 1, "side chat should appear immediately in Running now");
  const feed = stream.querySelector("#fwMainConsoleLiveFeed");
  assert.ok(feed, "live feed section should be rendered");
  assert.ok(feed.children.some((c) => c.textContent === "Running now (1)"), "header should show Running now (1)");

  // Clicking the Running now row jumps to the side chat
  runRows[0].click();
  assert.deepEqual(loaded, ["sky"]);

  // Immediately visible as a message bubble in the chat view
  const bubbles = stream.querySelectorAll(".is-side-chat-bubble");
  assert.equal(bubbles.length, 1, "side chat should appear immediately as a message bubble");
  assert.equal(bubbles[0].dataset.sideChatId, "sky");
  assert.equal(bubbles[0].dataset.sideChatStatus, "running");
  assert.equal(bubbles[0].querySelector(".orch-side-chat-bubble-title").textContent, "Side Chat · Ocean shaders");
  assert.equal(bubbles[0].querySelector(".orch-side-chat-bubble-status").textContent, "Running");
  assert.equal(bubbles[0].querySelector(".orch-side-chat-bubble-body").textContent, "Ocean shaders follow-up");

  // Clicking the bubble also opens the side chat
  bubbles[0].click();
  assert.deepEqual(loaded, ["sky", "sky"]);

  // 2. Live daemon sync arrives with the same thread now running -> NO duplicates
  ctx.allThreads = [{ thread_id: "sky", id: "sky", title: "Ocean shaders", status: "running", source: "Native", snippet: "Ocean shaders follow-up" }];
  ctx.renderMainConsoleLiveFeed();
  assert.equal(stream.querySelectorAll(".orch-feed-run").length, 1, "live sync must not duplicate Running now entry");
  assert.equal(stream.querySelectorAll(".is-side-chat-bubble").length, 1, "live sync must not duplicate message bubble");

  // 3. Live completion arrives -> removed from Running now, bubble reconciled in-place
  ctx.allThreads = [{ thread_id: "sky", id: "sky", title: "Ocean shaders", status: "completed", reply: "Shader uniforms updated." }];
  window.__fwRecordFinishedThread({ threadId: "sky", title: "Ocean shaders", reply: "Shader uniforms updated." });
  assert.equal(stream.querySelectorAll(".orch-feed-run").length, 0, "completed side chat must leave Running now");
  const reconciledBubbles = stream.querySelectorAll(".is-side-chat-bubble");
  assert.equal(reconciledBubbles.length, 1, "reconciliation must update bubble in-place without duplicates");
  assert.equal(reconciledBubbles[0].dataset.sideChatStatus, "completed");
  assert.equal(reconciledBubbles[0].querySelector(".orch-side-chat-bubble-status").textContent, "Completed");
  assert.equal(reconciledBubbles[0].querySelector(".orch-side-chat-bubble-body").textContent, "Shader uniforms updated.");
});

test("unrelated finished thread does not fabricate a side chat bubble", () => {
  const { window, stream } = setupHarness();

  window.__fwRecordFinishedThread({
    threadId: "unrelated-thread-99",
    title: "Background job",
    reply: "Done."
  });

  assert.equal(
    stream.querySelectorAll(".is-side-chat-bubble").length,
    0,
    "unrelated finished thread must not create a side chat bubble"
  );
});

test("bottom-left side chat toggle is an ad-hoc pill matching orch-floating-pill without 44px override", () => {
  const html = fs.readFileSync(path.join(__dirname, "..", "web", "index.html"), "utf8");
  const btnMatch = html.match(/<button\b[^>]*\bid="sideToggle"[^>]*>([^<]*)<\/button>/);
  assert.ok(btnMatch, "sideToggle button must exist in web/index.html");
  assert.equal(btnMatch[1].trim(), "ad-hoc", "sideToggle label must read 'ad-hoc'");
  assert.match(btnMatch[0], /\bclass="[^"]*\borch-floating-pill\b[^"]*"/, "sideToggle must use orch-floating-pill class");
  assert.match(btnMatch[0], /\baria-controls="sideChat"/, "sideToggle must preserve aria-controls='sideChat'");
  assert.match(btnMatch[0], /\baria-label="[^"]*ad-hoc[^"]*"/i, "sideToggle must keep clear ad-hoc aria-label");
  assert.match(btnMatch[0], /\btitle="[^"]*ad-hoc[^"]*"/i, "sideToggle must keep clear ad-hoc tooltip");
  assert.doesNotMatch(
    html,
    /#sideToggle[^{]*\{\s*min-height\s*:\s*44px\s*!important/,
    "sideToggle must not be forced to 44px min-height on mobile"
  );
});
