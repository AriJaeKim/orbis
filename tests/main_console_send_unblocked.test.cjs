const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

const html = fs.readFileSync(path.join(__dirname, "..", "web", "index.html"), "utf8").replace(/\r\n/g, "\n");

function section(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, "missing section: " + start);
  return html.slice(i, j);
}

test("Main Console releases liveDispatchKeys as soon as a Stay-in-Console turn registers so a second send is never blocked", async () => {
  const code = section("const liveDispatchKeys = new Set();", "const STEER_STATE_WAITING");
  assert.match(code, /opts\?\.onDispatched\?\.\(\)/, "runLiveOrchPrompt must release dispatchKey right after setOrchSendRunning");

  const turns = new Map();
  let nextId = 1;
  const resolvers = [];
  const dispatched = [];
  const win = {
    __fwActiveChatThreadId: "main",
    __fwWorkingTurns: turns,
    __fwEnsureConversationThread: async () => ({ threadId: "thr_" + nextId++, created: true, stayedInConsole: true }),
    __fwRecordLocalThreadMessage: () => {},
  };
  const fakeRow = () => ({ querySelector: () => null, append: () => {}, isConnected: true });
  const env = {
    window: win,
    document: { createElement: () => ({ setAttribute: () => {}, append: () => {}, addEventListener: () => {} }) },
    $: () => ({ value: "Auto" }),
    draft: { value: "" },
    inline: { value: "" },
    stream: { contains: () => true },
    demoRunning: false,
    liveRunning: () => turns.has(String(win.__fwActiveChatThreadId || "") || "__main__"),
    isAdhocRoutingActive: () => false,
    updateGoalClarity: () => {},
    openPage: () => {},
    afterSendPaint: (fn) => fn(),
    addEntry: () => ({ row: fakeRow() }),
    jumpToLatest: () => {},
    setStatus: () => {},
    setOrchSendRunning: (running, promptId, threadId) => {
      if (running) turns.set(String(threadId || "__main__"), { promptId, threadId });
      else turns.delete(String(threadId || "__main__"));
    },
    submitComposer: (_ev, opts) => new Promise((resolve) => {
      dispatched.push(opts.targetThreadId);
      resolvers.push(() => resolve({ ok: true, reply: "ok" }));
    }),
  };

  new Function(...Object.keys(env), code)(...Object.values(env));

  // Send #1 from Main Console while Stay-in-Console keeps activeThreadId === "main"
  const p1 = win.__fwOrchDispatchPrompt("First prompt");
  await new Promise((r) => setTimeout(r, 10));
  assert.deepEqual(dispatched, ["thr_1"]);
  // Main Console must NOT report running-here while thr_1 runs in background
  assert.equal(win.__fwOrchIsRunningHere(), false, "Main Console must not stay locked as running-here");

  // Send #2 immediately while thr_1 is STILL running — must NOT return { duplicate: true }!
  const p2 = win.__fwOrchDispatchPrompt("Investigate why colab isn't working");
  await new Promise((r) => setTimeout(r, 10));
  assert.deepEqual(dispatched, ["thr_1", "thr_2"], "Second prompt from Main Console must dispatch immediately");

  resolvers.forEach((r) => r());
  const [r1, r2] = await Promise.all([p1, p2]);
  assert.equal(r1.ok, true);
  assert.equal(r2.ok, true);
});
