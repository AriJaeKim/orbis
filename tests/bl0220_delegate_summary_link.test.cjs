const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const fs = require("node:fs");
const path = require("node:path");

const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
const transcriptJs = fs.readFileSync(path.join(__dirname, "../web/assets/thread_transcript.js"), "utf8");

const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const trayJs = fs.readFileSync(path.join(__dirname, "../web/assets/subthreads_tray.js"), "utf8");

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

test("native running cards and failed tray rows open their specific delegate runs", t => {
  const dom = new JSDOM("<main></main>", { runScripts: "outside-only" });
  t.after(() => dom.window.close());
  const ctx = dom.getInternalVMContext();
  const streamEl = ctx.document.querySelector("main");
  const openedIds = [];
  Object.assign(ctx, {
    __fwOpenSubagentInspector: id => openedIds.push(id),
    isDockedOrch: false, streamEl, titleEl: null, orchTitleEl: null, srcTagEl: null,
    isMainConsoleThread: () => false, bindT3WakeLinks() {}, t3WakeMarkup() {},
    openInspector: () => openedIds.push("GENERIC_INSPECTOR"),
  });
  vm.runInContext(transcriptJs + trayJs, ctx);
  vm.runInContext(sliceBetween(html, "function classifySubStatus(", "// Aliases bridge"), ctx);
  vm.runInContext(sliceBetween(html, "function renderConversation(", "window.__fwLoadChatThread = loadThread;"), ctx);

  const failed = {
    id: "del_3f3fe1f0fd744a1c288d9af3",
    parent_thread_id: "thr_cd3d0d35be6abad0f6e5c73d",
    provider: "agy",
    model: "gemini-4-neon",
    state: "failed",
    summary: "agy returned empty response (agy_empty_reply)"
  };
  const running = { ...failed, id: "del_running", state: "running", summary: "" };
  ctx.renderConversation(failed.parent_thread_id, { title: "Investigate" }, [], [failed, running], false, []);
  const cards = streamEl.querySelectorAll(".fw-chat-subagent-card");
  assert.equal(cards.length, 1);
  assert.equal(cards[0].dataset.subagentId, running.id);
  cards[0].querySelector(".fw-chat-subagent-head").click();
  cards[0].querySelector(".fw-chat-subagent-open").click();
  assert.deepEqual(openedIds, [running.id]);
  streamEl.querySelector(".fw-subthreads-toggle").click();
  const rows = streamEl.querySelectorAll(".fw-subthreads-row");
  assert.equal(rows.length, 2);
  const failedRow = [...rows].find(row => row.dataset.subagentId === failed.id);
  assert.ok(failedRow);
  failedRow.click();
  assert.deepEqual(openedIds, [running.id, failed.id]);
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
  ctx.routes = await import("../web/assets/generated/v1-routes.js");
  const read = sliceBetween(html, "async function readActivityThread(", "async function openThreadInFullChatById(");
  vm.runInContext(read.replace('import("./assets/generated/v1-routes.js")', 'routes'), ctx);

  const detail = await ctx.readActivityThread("del_3f3fe1f0fd744a1c288d9af3", null);
  assert.deepEqual(calls, ["/v1/delegates/del_3f3fe1f0fd744a1c288d9af3"]);
  assert.equal(detail.ok, true);
  assert.equal(detail.thread_id, "del_3f3fe1f0fd744a1c288d9af3");
  assert.equal(detail.parent_thread_id, "thr_cd3d0d35be6abad0f6e5c73d");
  assert.equal(detail.summary, "Clean worker output");
  assert.equal(detail.messages.length, 1);
  assert.equal(detail.messages[0].content, "Clean worker output");
  await ctx.readActivityThread("task:2/3", null);
  assert.equal(calls.at(-1), "/v1/delegates/task%3A2%2F3");
});
