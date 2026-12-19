const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const fs = require("node:fs");
const path = require("node:path");

const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
const transcriptJs = fs.readFileSync(path.join(__dirname, "../web/assets/thread_transcript.js"), "utf8");

function makeElement(tag = "div") {
  return {
    tagName: tag.toUpperCase(),
    style: {},
    dataset: {},
    children: [],
    className: "",
    textContent: "",
    innerHTML: "",
    setAttribute() {},
    querySelector() { return null; },
    querySelectorAll() { return []; },
    replaceChildren(...nodes) { this.children = [...nodes]; },
    append(...nodes) { this.children.push(...nodes); },
    appendChild(node) { this.children.push(node); return node; },
    addEventListener(type, handler) { this["on" + type] = handler; },
    click() { if (this.onclick) this.onclick(); }
  };
}

function sliceBetween(src, start, end) {
  const i = src.indexOf(start);
  const j = src.indexOf(end, i);
  assert.ok(i >= 0 && j > i, `missing slice ${start} .. ${end}`);
  return src.slice(i, j);
}

test("delegatePreview unwraps agy response envelopes and hides empty agy telemetry JSON", () => {
  const ctx = vm.createContext({});
  vm.runInContext(sliceBetween(html, "function delegatePreview(", "function subsCardPreview"), ctx);

  assert.equal(
    ctx.delegatePreview(JSON.stringify({ status: "SUCCESS", response: "  Fixed bug  ", usage: { input_tokens: 10 } })),
    "Fixed bug"
  );
  assert.equal(
    ctx.delegatePreview(JSON.stringify({ result: { status: "SUCCESS", response: "Nested reply" } })),
    "Nested reply"
  );
  const emptyAgy = JSON.stringify({
    status: "SUCCESS",
    response: "",
    usage: { input_tokens: 14183, output_tokens: 483 }
  });
  assert.equal(ctx.delegatePreview(emptyAgy, true), "");
  assert.equal(ctx.delegatePreview(emptyAgy, false), "Empty response");
});

test("renderConversation renders clickable native delegate card opening the specific delegate run", () => {
  const streamEl = makeElement("div");
  const openedIds = [];
  const ctx = vm.createContext({
    document: { createElement: makeElement },
    window: {
      __fwOpenSubagentInspector: (id) => openedIds.push(id),
      __fwCreateChatEntry: () => makeElement("article")
    },
    isDockedOrch: false,
    orchStream: null,
    streamEl,
    titleEl: makeElement("div"),
    orchTitleEl: makeElement("div"),
    srcTagEl: makeElement("div"),
    MAIN_CONSOLE_TITLE: "Main",
    isMainConsoleThread: () => false,
    bindT3WakeLinks: () => {},
    t3WakeMarkup: () => null,
    fwThreadMessageKind: (r) => r,
    esc: (s) => String(s || ""),
    openInspector: () => openedIds.push("GENERIC_INSPECTOR"),
    loadThread: () => {}
  });
  ctx.globalThis = ctx;
  vm.runInContext(transcriptJs, ctx);
  ctx.window.fwThreadTranscript = ctx.fwThreadTranscript;
  vm.runInContext(sliceBetween(html, "function classifySubStatus(", "// Aliases bridge"), ctx);
  vm.runInContext(sliceBetween(html, "function renderConversation(", "window.__fwLoadChatThread = loadThread;"), ctx);

  const delegates = [{
    id: "del_3f3fe1f0fd744a1c288d9af3",
    parent_thread_id: "thr_cd3d0d35be6abad0f6e5c73d",
    provider: "agy",
    model: "gemini-4-neon",
    state: "failed",
    summary: "agy returned empty response (agy_empty_reply)"
  }];

  ctx.renderConversation("thr_cd3d0d35be6abad0f6e5c73d", { title: "Investigate" }, [], delegates, false, []);
  assert.equal(streamEl.children.length, 1);
  const card = streamEl.children[0];
  assert.equal(card.className, "fw-chat-subagent-card");
  card.click();
  assert.deepEqual(openedIds, ["del_3f3fe1f0fd744a1c288d9af3"]);
});

test("readActivityThread falls back to /v1/delegates/{id} for native delegate runs", async () => {
  const calls = [];
  const ctx = vm.createContext({
    AbortSignal: { timeout: () => undefined },
    fwReadThread: async () => ({ ok: false, status: 404 }),
    agentStatus: (d) => d.state || "unknown",
    fetch: async (url) => {
      calls.push(url);
      return {
        ok: true,
        json: async () => ({
          schema_version: 1,
          delegate: {
            id: "del_3f3fe1f0fd744a1c288d9af3",
            parent_thread_id: "thr_cd3d0d35be6abad0f6e5c73d",
            provider: "agy",
            model: "gemini-4-neon",
            state: "completed",
            summary: JSON.stringify({ status: "SUCCESS", response: "Clean worker output" }),
            started_at: "2026-12-17T06:00:00Z",
            updated_at: "2026-12-17T06:01:00Z"
          }
        })
      };
    }
  });
  vm.runInContext(sliceBetween(html, "function delegatePreview(", "function subsCardPreview"), ctx);
  vm.runInContext(sliceBetween(html, "async function readActivityThread(", "async function openThreadInFullChatById("), ctx);

  const detail = await ctx.readActivityThread("del_3f3fe1f0fd744a1c288d9af3", null);
  assert.deepEqual(calls, ["/v1/delegates/del_3f3fe1f0fd744a1c288d9af3"]);
  assert.equal(detail.ok, true);
  assert.equal(detail.thread_id, "del_3f3fe1f0fd744a1c288d9af3");
  assert.equal(detail.parent_thread_id, "thr_cd3d0d35be6abad0f6e5c73d");
  assert.equal(detail.summary, "Clean worker output");
  assert.equal(detail.messages.length, 1);
  assert.equal(detail.messages[0].content, "Clean worker output");
});
